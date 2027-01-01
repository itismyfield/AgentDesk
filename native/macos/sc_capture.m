#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ColorSync/ColorSync.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreImage/CoreImage.h>
#import <ImageIO/ImageIO.h>

extern uint32_t adk_capture_pixels(double, double, double);
extern void adk_capture_frame(void *, const void *, size_t, uint32_t, uint32_t);
extern void adk_capture_failed(void *, bool);
extern void adk_capture_release(void *);
extern void adk_native_fault(const char *, const char *, const char *);

static bool adk_guard(const char *place, void (NS_NOESCAPE ^body)(void)) {
    @autoreleasepool {
        @try {
            body();
            return true;
        } @catch (NSException *fault) {
            adk_native_fault(place, fault.name.UTF8String, fault.reason.UTF8String);
        } @catch (...) {
            adk_native_fault(place, NULL, NULL);
        }
        return false;
    }
}

bool adk_guarded(const char *place, void (*body)(void *), void *context) {
    return adk_guard(place, ^{
        body(context);
    });
}

API_AVAILABLE(macos(12.3))
@interface ADKCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic) void *sender;
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic, strong) CIContext *context;
@property(nonatomic) BOOL stopped;
@property(nonatomic, strong) NSObject *lastTap;
@end

@implementation ADKCapture
- (void)dealloc {
    adk_capture_release(_sender);
}

- (void)stop {
    @synchronized (self) {
        if (_stopped) return;
        _stopped = YES;
        SCStream *stream = _stream;
        _stream = nil;
        adk_guard("capture stop", ^{
            [stream stopCaptureWithCompletionHandler:nil];
        });
    }
}

- (void)failed:(BOOL)windowClosed {
    @synchronized (self) {
        if (_stopped) return;
        adk_capture_failed(_sender, windowClosed);
        [self stop];
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    [self failed:YES];
}

- (SCStreamConfiguration *)configuration:(int32_t)fps {
    SCStreamConfiguration *config = [SCStreamConfiguration new];
    config.width = 1280;
    config.height = 1280;
    config.minimumFrameInterval = CMTimeMake(1, fps);
    config.queueDepth = 3;
    config.showsCursor = NO;
    config.scalesToFit = YES;
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    if (@available(macOS 14.0, *)) config.ignoreShadowsSingleWindow = YES;
    return config;
}

- (void)start:(pid_t)pid windowID:(CGWindowID)windowID {
    if (!CGPreflightScreenCaptureAccess()) {
        [self failed:NO];
        return;
    }
    CGMainDisplayID();
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
        completionHandler:^(SCShareableContent *content, NSError *error) {
        bool opened = adk_guard("capture open", ^{
            [self open:content pid:pid windowID:windowID];
        });
        if (!opened) [self failed:NO];
    }];
}

- (void)open:(SCShareableContent *)content pid:(pid_t)pid windowID:(CGWindowID)windowID {
    SCContentFilter *filter = nil;
    for (SCWindow *window in content.windows) {
        if (window.windowID != windowID || window.owningApplication.processID != pid) continue;
        filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:window];
        break;
    }
    if (!filter) {
        [self failed:content != nil];
        return;
    }
    @synchronized (self) {
        if (self.stopped) return;
        self.context = [CIContext contextWithOptions:nil];
        self.stream = [[SCStream alloc] initWithFilter:filter configuration:[self configuration:30] delegate:self];
        dispatch_queue_t queue = dispatch_queue_create("adk.handoff.capture", DISPATCH_QUEUE_SERIAL);
        if (![self.stream addStreamOutput:self type:SCStreamOutputTypeScreen
                       sampleHandlerQueue:queue error:NULL]) {
            [self failed:NO];
            return;
        }
        [self.stream startCaptureWithCompletionHandler:^(NSError *failure) {
            if (failure) [self failed:NO];
        }];
    }
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    bool encoded = adk_guard("capture frame", ^{
        if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
        NSDictionary *info = attachments.firstObject;
        SCFrameStatus status = [info[SCStreamFrameInfoStatus] integerValue];
        if (status == SCFrameStatusStopped) {
            [self failed:YES];
            return;
        }
        CVPixelBufferRef buffer = CMSampleBufferGetImageBuffer(sample);
        if (!buffer || status != SCFrameStatusComplete) return;
        NSDictionary *rect = info[SCStreamFrameInfoContentRect];
        CGRect content;
        if (!rect || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)rect, &content)) return;
        double factor = [info[SCStreamFrameInfoScaleFactor] doubleValue];
        double scale = [info[SCStreamFrameInfoContentScale] doubleValue];
        if (!(scale > 0 && factor > 0) || CGRectIsEmpty(content)) return;
        uint32_t target_w = adk_capture_pixels(content.size.width, factor, scale);
        uint32_t target_h = adk_capture_pixels(content.size.height, factor, scale);
        if (!target_w || !target_h) return;
        CIImage *image = [CIImage imageWithCVPixelBuffer:buffer];
        CGRect crop = CGRectApplyAffineTransform(content, CGAffineTransformMakeScale(factor, factor));
        crop.origin.y = image.extent.size.height - CGRectGetMaxY(crop);
        crop = CGRectIntersection(image.extent, CGRectIntegral(crop));
        if (CGRectIsEmpty(crop)) return;
        CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        NSData *jpeg = [self.context JPEGRepresentationOfImage:[image imageByCroppingToRect:crop]
            colorSpace:rgb options:@{(__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @0.72}];
        CGColorSpaceRelease(rgb);
        if (jpeg.length) adk_capture_frame(self.sender, jpeg.bytes, jpeg.length, target_w, target_h);
    });
    if (!encoded) [self failed:NO];
}
@end

void *adk_capture_start(pid_t pid, CGWindowID windowID, void *sender) {
    if (@available(macOS 12.3, *)) {
        __block ADKCapture *capture = nil;
        bool started = adk_guard("capture start", ^{
            capture = [ADKCapture new];
            capture.sender = sender;
            [capture start:pid windowID:windowID];
        });
        if (started) return (__bridge_retained void *)capture;
        [capture stop];
        return NULL;
    }
    adk_capture_release(sender);
    return NULL;
}

API_AVAILABLE(macos(12.3))
void adk_capture_tap(void *handle) {
    ADKCapture *capture = (__bridge ADKCapture *)handle;
    bool tapped = adk_guard("capture tap", ^{
        NSObject *tap = [NSObject new];
        @synchronized (capture) {
            if (!capture.lastTap) {
                [capture.stream updateConfiguration:[capture configuration:60] completionHandler:nil];
            }
            capture.lastTap = tap;
        }
        __weak ADKCapture *target = capture;
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC / 2),
                       dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            ADKCapture *current = target;
            bool slowed = adk_guard("capture tap end", ^{
                @synchronized (current) {
                    if (current.lastTap != tap) return;
                    current.lastTap = nil;
                    [current.stream updateConfiguration:[current configuration:30] completionHandler:nil];
                }
            });
            if (!slowed) [current failed:NO];
        });
    });
    if (!tapped) [capture failed:NO];
}

void adk_capture_stop(void *handle) {
    if (@available(macOS 12.3, *)) {
        adk_guard("capture release", ^{
            ADKCapture *capture = (__bridge_transfer ADKCapture *)handle;
            [capture stop];
        });
    }
}

static NSDictionary *adk_frame(CGRect r) {
    if (!isfinite(r.origin.x) || !isfinite(r.origin.y) || !isfinite(r.size.width) || !isfinite(r.size.height)) return nil;
    return @{@"x":@(r.origin.x), @"y":@(r.origin.y), @"width":@(r.size.width), @"height":@(r.size.height)};
}

static NSData *adk_windows(NSArray *windows, bool terminal, bool titles, CGDirectDisplayID screen, uint64_t target) {
    CGRect area = CGRectZero;
    NSMutableDictionary *frames = [NSMutableDictionary dictionary];
    if (target) {
        if (screen && (CGDisplayIsMain(screen) || !CGDisplayIsActive(screen))) return nil;
        area = CGDisplayBounds(screen ? screen : CGMainDisplayID());
        NSDictionary *bounds = adk_frame(area);
        if (!bounds || (screen && CGRectIsEmpty(area))) return nil;
        frames[screen ? @"display" : @"main"] = bounds;
    }
    NSMutableArray *rows = [NSMutableArray array];
    for (NSDictionary *window in windows) {
        int layer = [window[(__bridge NSString *)kCGWindowLayer] intValue];
        if (layer && (!target || layer < 0 || layer >= NSMainMenuWindowLevel)) continue;
        NSNumber *wid = window[(__bridge NSString *)kCGWindowNumber];
        NSNumber *pid = window[(__bridge NSString *)kCGWindowOwnerPID];
        if (!target) {
            if (!wid || !pid) continue;
            if (terminal && ![[NSRunningApplication runningApplicationWithProcessIdentifier:pid.intValue].bundleIdentifier
                              isEqual:@"com.apple.Terminal"]) continue;
            [rows addObject:@{@"pid":pid, @"window_id":wid,
                              @"title":titles ? (window[(__bridge NSString *)kCGWindowName] ?: @"") : @""}];
            continue;
        }
        CFDictionaryRef bounds = (__bridge CFDictionaryRef)window[(__bridge NSString *)kCGWindowBounds];
        CGRect r;
        bool readable = wid && pid && bounds && CGRectMakeWithDictionaryRepresentation(bounds, &r);
        if (readable && CGRectIsNull(r)) continue;
        NSMutableDictionary *frame = readable ? [adk_frame(r) mutableCopy] : nil;
        if (!frame) {
            if (screen) return nil;
            continue;
        }
        frame[@"pid"] = pid;
        frame[@"window_id"] = wid;
        frames[wid.stringValue] = frame;
        if (screen && CGRectIntersectsRect(area, r))
            frames[wid.unsignedLongLongValue == target ? @"present" : @"other"] = @YES;
    }
    return [NSJSONSerialization dataWithJSONObject:target ? (id)frames : rows options:0 error:NULL];
}

char *adk_window_json(CFArrayRef list, bool terminal, bool titles, CGDirectDisplayID screen, uint64_t target) {
    __block char *result = NULL;
    adk_guard("window json", ^{
        NSData *data = adk_windows((__bridge NSArray *)list, terminal, titles, screen, target);
        if (data) result = strndup(data.bytes, data.length);
    });
    return result;
}

char *adk_window_list(bool terminal, bool titles, CGDirectDisplayID screen, uint64_t target) {
    __block char *result = NULL;
    adk_guard("window list", ^{
        if (titles && !CGPreflightScreenCaptureAccess()) return;
        CGWindowListOption options = kCGWindowListExcludeDesktopElements;
        if (target) options |= kCGWindowListOptionOnScreenOnly;
        CFArrayRef windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID);
        if (!windows) return;
        result = adk_window_json(windows, terminal, titles, screen, target);
        CFRelease(windows);
    });
    return result;
}

bool adk_display_bounds(const char *display, double *bounds) {
    __block bool found = false;
    adk_guard("display bounds", ^{
        CFUUIDRef uuid = CFUUIDCreateFromString(NULL, (__bridge CFStringRef)[NSString stringWithUTF8String:display]);
        if (!uuid) return;
        CGDirectDisplayID screen = CGDisplayGetDisplayIDFromUUID(uuid);
        CFRelease(uuid);
        if (!screen || !CGDisplayIsOnline(screen)) return;
        CGRect r = CGDisplayBounds(screen);
        bounds[0] = r.origin.x;
        bounds[1] = r.origin.y;
        bounds[2] = r.size.width;
        bounds[3] = r.size.height;
        found = !CGRectIsEmpty(r);
    });
    return found;
}

void adk_app_name(pid_t pid, char *name, size_t cap) {
    bool read = adk_guard("app name", ^{
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        [app.localizedName getCString:name maxLength:cap encoding:NSUTF8StringEncoding];
    });
    if (!read && cap) name[0] = 0;
}

static size_t adk_shrink(const uint8_t *bytes, size_t len, uint8_t *dst, size_t cap) {
    NSData *jpeg = [NSData dataWithBytesNoCopy:(void *)bytes length:len freeWhenDone:NO];
    CGImageSourceRef src = CGImageSourceCreateWithData((__bridge CFDataRef)jpeg, NULL);
    if (!src) return 0;
    NSDictionary *options = @{(__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
                              (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @360};
    CGImageRef image = CGImageSourceCreateThumbnailAtIndex(src, 0, (__bridge CFDictionaryRef)options);
    CFRelease(src);
    if (!image) return 0;
    NSMutableData *data = [NSMutableData data];
    CGImageDestinationRef dest = CGImageDestinationCreateWithData((__bridge CFMutableDataRef)data, CFSTR("public.jpeg"), 1, NULL);
    if (dest) CGImageDestinationAddImage(dest, image, NULL);
    CGImageRelease(image);
    if (!dest) return 0;
    bool ok = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    if (!ok || data.length > cap) return 0;
    memcpy(dst, data.bytes, data.length);
    return data.length;
}

size_t adk_thumbnail(const uint8_t *bytes, size_t len, uint8_t *dst, size_t cap) {
    __block size_t size = 0;
    adk_guard("thumbnail", ^{
        size = adk_shrink(bytes, len, dst, cap);
    });
    return size;
}
