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
                SCStreamConfiguration *config = [SCStreamConfiguration new];
                config.width = 1280;
                config.height = 1280;
                config.minimumFrameInterval = CMTimeMake(1, 30);
                config.queueDepth = 3;
                config.showsCursor = NO;
                config.scalesToFit = YES;
                config.pixelFormat = kCVPixelFormatType_32BGRA;
                if (@available(macOS 14.0, *)) config.ignoreShadowsSingleWindow = YES;
                self.context = [CIContext contextWithOptions:nil];
                self.stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:self];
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

void adk_capture_stop(void *handle) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            ADKCapture *capture = (__bridge_transfer ADKCapture *)handle;
            [capture stop];
        }
    }
}
