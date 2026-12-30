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

bool adk_display_mirrored(void) {
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(0, NULL, &count) != kCGErrorSuccess || !count) return false;
    CGDirectDisplayID *screens = calloc(count, sizeof(*screens));
    if (!screens) return false;
    bool mirrored = false;
    if (CGGetOnlineDisplayList(count, screens, &count) == kCGErrorSuccess) {
        for (uint32_t i = 0; i < count; i++) {
            if (CGDisplayIsInMirrorSet(screens[i])) {
                mirrored = true;
                break;
            }
        }
    }
    free(screens);
    return mirrored;
}

static CGDirectDisplayID display_id(const char *display) {
    CFUUIDRef uuid = CFUUIDCreateFromString(NULL, (__bridge CFStringRef)[NSString stringWithUTF8String:display]);
    if (!uuid) return kCGNullDirectDisplay;
    CGDirectDisplayID screen = CGDisplayGetDisplayIDFromUUID(uuid);
    CFRelease(uuid);
    return screen;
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
        [_stream stopCaptureWithCompletionHandler:nil];
        _stream = nil;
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

- (void)start:(pid_t)pid windowID:(CGWindowID)windowID displayID:(CGDirectDisplayID)displayID {
    if (!CGPreflightScreenCaptureAccess()) {
        [self failed:NO];
        return;
    }
    CGMainDisplayID();
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
        completionHandler:^(SCShareableContent *content, NSError *error) {
        SCContentFilter *filter = nil;
        if (displayID) {
            for (SCDisplay *display in content.displays) {
                if (display.displayID != displayID) continue;
                filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
                break;
            }
        } else {
            for (SCWindow *window in content.windows) {
                if (window.windowID != windowID || window.owningApplication.processID != pid) continue;
                filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:window];
                break;
            }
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
    }];
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    @autoreleasepool {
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
        NSData *jpeg = [_context JPEGRepresentationOfImage:[image imageByCroppingToRect:crop]
            colorSpace:rgb options:@{(__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @0.72}];
        CGColorSpaceRelease(rgb);
        if (jpeg.length) adk_capture_frame(_sender, jpeg.bytes, jpeg.length, target_w, target_h);
    }
}
@end

void *adk_capture_start(pid_t pid, CGWindowID windowID, const char *display, void *sender) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            ADKCapture *capture = [ADKCapture new];
            capture.sender = sender;
            CGDirectDisplayID screen = display ? display_id(display) : kCGNullDirectDisplay;
            if (display && !screen) return NULL;
            [capture start:pid windowID:windowID displayID:screen];
            return (__bridge_retained void *)capture;
        }
        adk_capture_release(sender);
        return NULL;
    }
}

API_AVAILABLE(macos(12.3))
void adk_capture_tap(void *handle) {
    @autoreleasepool {
        ADKCapture *capture = (__bridge ADKCapture *)handle;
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
            @synchronized (current) {
                if (current.lastTap != tap) return;
                current.lastTap = nil;
                [current.stream updateConfiguration:[current configuration:30] completionHandler:nil];
            }
        });
    }
}

void adk_capture_stop(void *handle) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            ADKCapture *capture = (__bridge_transfer ADKCapture *)handle;
            [capture stop];
        }
    }
}

char *adk_window_list(bool terminal, bool titles, const char *display, uint64_t target) {
    @autoreleasepool {
        if (titles && !CGPreflightScreenCaptureAccess()) return NULL;
        CGRect area = CGRectZero;
        NSMutableDictionary *frames = [NSMutableDictionary dictionary];
        if (display) {
            CGDirectDisplayID screen = display_id(display);
            if (!screen || CGDisplayIsMain(screen) || !CGDisplayIsActive(screen)) return NULL;
            area = CGDisplayBounds(screen);
            frames[@"display"] = @{@"x":@(area.origin.x), @"y":@(area.origin.y),
                                   @"width":@(area.size.width), @"height":@(area.size.height)};
        }
        CGWindowListOption options = kCGWindowListExcludeDesktopElements;
        if (target) options |= kCGWindowListOptionOnScreenOnly;
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(options, kCGNullWindowID));
        if (!windows) return NULL;
        NSMutableArray *rows = [NSMutableArray array];
        for (NSDictionary *window in windows) {
            int layer = [window[(__bridge NSString *)kCGWindowLayer] intValue];
            if (layer && (!target || layer < 0 || layer >= NSMainMenuWindowLevel)) continue;
            NSNumber *wid = window[(__bridge NSString *)kCGWindowNumber];
            NSNumber *pid = window[(__bridge NSString *)kCGWindowOwnerPID];
            if (!target) {
                if (terminal && ![[NSRunningApplication runningApplicationWithProcessIdentifier:pid.intValue].bundleIdentifier
                                  isEqual:@"com.apple.Terminal"]) continue;
                [rows addObject:@{@"pid":pid, @"window_id":wid,
                                  @"title":titles ? (window[(__bridge NSString *)kCGWindowName] ?: @"") : @""}];
                continue;
            }
            CGRect r;
            if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)window[(__bridge NSString *)kCGWindowBounds], &r)) return NULL;
            frames[wid.stringValue] = @{@"pid":pid, @"window_id":wid, @"x":@(r.origin.x), @"y":@(r.origin.y),
                                        @"width":@(r.size.width), @"height":@(r.size.height)};
            if (display && CGRectIntersectsRect(area, r))
                frames[wid.unsignedLongLongValue == target ? @"present" : @"other"] = @YES;
        }
        id result = target ? (id)frames : rows;
        NSData *data = [NSJSONSerialization dataWithJSONObject:result options:0 error:NULL];
        return data ? strndup(data.bytes, data.length) : NULL;
    }
}

void adk_app_name(pid_t pid, char *name, size_t cap) {
    @autoreleasepool {
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        [app.localizedName getCString:name maxLength:cap encoding:NSUTF8StringEncoding];
    }
}

size_t adk_thumbnail(const uint8_t *bytes, size_t len, uint8_t *dst, size_t cap) {
    @autoreleasepool {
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
}
