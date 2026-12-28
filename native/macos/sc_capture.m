#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreImage/CoreImage.h>
#import <ImageIO/ImageIO.h>

extern uint32_t adk_capture_pixels(double, double, double);
extern void adk_capture_frame(void *, const void *, size_t, uint32_t, uint32_t);
extern void adk_capture_failed(void *, bool);
extern void adk_capture_release(void *);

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

- (void)start:(pid_t)pid windowID:(CGWindowID)windowID {
    if (!CGPreflightScreenCaptureAccess()) {
        [self failed:NO];
        return;
    }
    CGMainDisplayID();
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
        completionHandler:^(SCShareableContent *content, NSError *error) {
        for (SCWindow *window in content.windows) {
            if (window.windowID != windowID || window.owningApplication.processID != pid) continue;
            @synchronized (self) {
                if (self.stopped) return;
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:window];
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
                return;
            }
        }
        [self failed:content != nil];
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

void *adk_capture_start(pid_t pid, CGWindowID windowID, void *sender) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            ADKCapture *capture = [ADKCapture new];
            capture.sender = sender;
            [capture start:pid windowID:windowID];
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

extern AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *) __attribute__((weak_import));

static id attribute(AXUIElementRef element, CFStringRef key, AXError *error) {
    CFTypeRef value = NULL;
    *error = AXUIElementCopyAttributeValue(element, key, &value);
    return CFBridgingRelease(value);
}

typedef enum {
    ADKClear = 0, ADKPassword = 1, ADKAccessDenied = -1, ADKNoWindowAPI = -2,
    ADKNoApplication = -3, ADKWindowListFailed = -4, ADKWindowIDFailed = -5,
    ADKWindowNotFound = -6, ADKDeadline = -7, ADKUnresponsive = -8, ADKDepthLimit = -9,
    ADKRoleFailed = -10, ADKSubroleFailed = -11, ADKChildrenFailed = -12,
    ADKEmptyWebArea = -13, ADKEmptyWindow = -14
} ADKInspection;

static ADKInspection inspectionError(AXError error, ADKInspection reason) {
    if (error == kAXErrorCannotComplete) return ADKUnresponsive;
    if (error == kAXErrorAPIDisabled) return ADKAccessDenied;
    return reason;
}

static ADKInspection passwordField(AXUIElementRef element, double deadline, int depth) {
    if (depth > 64) return ADKDepthLimit;
    if (NSProcessInfo.processInfo.systemUptime >= deadline) return ADKDeadline;
    AXError error;
    NSString *role = attribute(element, kAXRoleAttribute, &error);
    if (error || ![role isKindOfClass:NSString.class] || !role.length) return inspectionError(error, ADKRoleFailed);
    if ([role isEqual:@"AXSecureTextField"]) return ADKPassword;
    NSString *sub = attribute(element, kAXSubroleAttribute, &error);
    if ([sub isEqual:@"AXSecureTextField"]) return ADKPassword;
    BOOL absent = !sub && (error == kAXErrorAttributeUnsupported || error == kAXErrorNoValue);
    if (!absent && (error || ![sub isKindOfClass:NSString.class])) return inspectionError(error, ADKSubroleFailed);
    BOOL web = [role isEqual:@"AXWebArea"];
    BOOL container = !depth || web || [role isEqual:@"AXUnknown"] || [role isEqual:@"AXGroup"] ||
        [role isEqual:@"AXScrollArea"] || [role isEqual:@"AXSheet"] || [role isEqual:@"AXDialog"];
    NSArray *children = attribute(element, kAXChildrenAttribute, &error);
    if (error == kAXErrorAttributeUnsupported && !container) return ADKClear;
    if (error || ![children isKindOfClass:NSArray.class]) return inspectionError(error, ADKChildrenFailed);
    if (web && !children.count) return ADKEmptyWebArea;
    if (!depth && !children.count) return ADKEmptyWindow;
    for (id child in children) {
        if (CFGetTypeID((__bridge CFTypeRef)child) != AXUIElementGetTypeID()) return ADKChildrenFailed;
        ADKInspection result = passwordField((__bridge AXUIElementRef)child, deadline, depth + 1);
        if (result != ADKClear) return result;
    }
    return ADKClear;
}

int adk_window_info(pid_t pid, CGWindowID wid, char *name, size_t cap) {
    @autoreleasepool {
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        [app.localizedName getCString:name maxLength:cap encoding:NSUTF8StringEncoding];
        if (!AXIsProcessTrusted()) return ADKAccessDenied;
        if (!_AXUIElementGetWindow) return ADKNoWindowAPI;
        double deadline = NSProcessInfo.processInfo.systemUptime + 2;
        AXUIElementRef owner = AXUIElementCreateApplication(pid);
        if (!owner) return ADKNoApplication;
        AXUIElementSetMessagingTimeout(owner, 0.3);
        AXError error;
        NSArray *windows = attribute(owner, kAXWindowsAttribute, &error);
        CFRelease(owner);
        if (error || ![windows isKindOfClass:NSArray.class]) return inspectionError(error, ADKWindowListFailed);
        ADKInspection result = ADKWindowNotFound;
        for (id item in windows) {
            if (NSProcessInfo.processInfo.systemUptime >= deadline) return ADKDeadline;
            if (CFGetTypeID((__bridge CFTypeRef)item) != AXUIElementGetTypeID()) return ADKWindowListFailed;
            AXUIElementRef window = (__bridge AXUIElementRef)item;
            CGWindowID candidate = 0;
            error = _AXUIElementGetWindow(window, &candidate);
            if (error) {
                result = inspectionError(error, ADKWindowIDFailed);
            } else if (candidate == wid) {
                result = passwordField(window, deadline, 0);
                break;
            }
        }
        return NSProcessInfo.processInfo.systemUptime >= deadline ? ADKDeadline : result;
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
