#import "Corners.h"
#import "Host.h"
#import "DisplayPolicy.h"
#import "Rate.h"
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <QuartzCore/QuartzCore.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
extern void startPatternAudio(void);
static bool patternAudio;
void frostlightPatternAudio(void) { patternAudio = true; }
static dispatch_semaphore_t slots, credits;
static VTCompressionSessionRef encoder;
static CGDirectDisplayID targetID;
static int encodedWidth, encodedHeight;
static int currentMbps, ceilingMbps;
static _Atomic int outstanding;
static _Atomic int64_t sentPTS, burstStartPTS;
static _Atomic size_t burstBytes;

// Only the serial input reader updates the feedback windows. The encoder
// consumes the latest targets without doing VideoToolbox work on that reader.
static AdaptiveRate feedback;
static _Atomic int targetMbps, targetFPS, spatialLevel;

void acknowledgeFrame(uint64_t ackUs, uint64_t decodeUs, uint64_t queuedUs, uint32_t bytes) {
    if (outstanding > 0) {
        observeFrame(&feedback, CACurrentMediaTime(), ackUs, decodeUs, queuedUs, bytes);
        targetMbps = feedback.mbps;
        targetFPS = feedback.fps;
        spatialLevel = feedback.level;
        mainFrameAcknowledged();
        outstanding--;
        dispatch_semaphore_signal(credits);
    }
}

static void updateRate(void) {
    int mbps = targetMbps;
    if (!mbps || mbps == currentMbps)
        return;
    if (!VTSessionSetProperty(encoder, kVTCompressionPropertyKey_AverageBitRate,
                              (__bridge CFNumberRef) @(mbps * 1000000)))
        currentMbps = mbps;
}

static NSData *annexB(CMSampleBufferRef sample) {
    NSMutableData *packet = [NSMutableData data];
    const uint8_t start[] = {0, 0, 0, 1};
    NSArray *info = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, true);
    if (![info[0][(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue]) {
        for (int i = 0; i < 2; i++) {
            const uint8_t *p;
            size_t len;
            if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    CMSampleBufferGetFormatDescription(sample), i, &p, &len, NULL, NULL))
                frostlightExit(2);
            [packet appendBytes:start length:4];
            [packet appendBytes:p length:len];
        }
    }
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t size = CMBlockBufferGetDataLength(block), offset = packet.length;
    packet.length += size;
    uint8_t *p = (uint8_t *)packet.mutableBytes + offset;
    if (CMBlockBufferCopyDataBytes(block, 0, size, p))
        frostlightExit(2);
    while (size >= 4) {
        uint32_t len;
        memcpy(&len, p, 4);
        len = ntohl(len);
        if (len > size - 4)
            frostlightExit(2);
        memcpy(p, start, 4);
        p += 4 + len;
        size -= 4 + len;
    }

    if (size || packet.length <= 4 || packet.length > MAX_PACKET)
        fail(@"Invalid encoded frame");
    return packet;
}

static void encoded(void *ctx __unused, void *ref __unused, OSStatus status,
                    VTEncodeInfoFlags flags __unused, CMSampleBufferRef sample) {
    @autoreleasepool {
        if (status)
            frostlightExit(2);
        if (!sample) {
            dispatch_semaphore_signal(slots);
            return;
        }
        // Limit the number of frames queued inside SSH on a slow link.
        if (dispatch_semaphore_wait(credits, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)))
            frostlightExit(2);
        outstanding++;
        NSData *packet = annexB(sample);
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        int64_t us = CMTimeConvertScale(pts, 1000000, 0).value;
        frostlightMedia(packet.bytes, packet.length, us, (uintptr_t)ref, false);
        sentPTS = us;
        if (us >= burstStartPTS && packet.length > burstBytes)
            burstBytes = packet.length;
        dispatch_semaphore_signal(slots);
    }
}

// ScreenCaptureKit may deliver old-size buffers after a mode change. Switch
// encoders on the serial encode queue only when the new pixels arrive.
static void setupEncoder(int width, int height, bool window) {
    if (width == encodedWidth && height == encodedHeight)
        return;
    if (encoder) {
        VTCompressionSessionCompleteFrames(encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        encoder = NULL;
    }
    encodedWidth = width;
    encodedHeight = height;
    NSDictionary *spec = @{
        (__bridge id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES,
        (__bridge id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl : @YES
    };
    NSDictionary *source = nil;
    if (window)
        source = @{
            (__bridge id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
            (__bridge id)kCVPixelBufferIOSurfacePropertiesKey : @{}
        };
    OSStatus err = VTCompressionSessionCreate(
        NULL, width, height, kCMVideoCodecType_H264, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)source, NULL, encoded, NULL, &encoder);
    if (err)
        fail([NSString stringWithFormat:@"VideoToolbox create %d", err]);
    NSDictionary *props = @{
        (__bridge id)kVTCompressionPropertyKey_RealTime : @YES,
        (__bridge id)kVTCompressionPropertyKey_AllowFrameReordering : @NO,
        (__bridge id)kVTCompressionPropertyKey_ExpectedFrameRate : @60,
        // SSH delivers in order and reconnects start with a fresh encoder.
        // Frequent IDRs steal bits from scrolling text and stall multiplexed audio.
        (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameInterval : @600,
        (__bridge id)kVTCompressionPropertyKey_YCbCrMatrix :
            (__bridge id)kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
        (__bridge id)kVTCompressionPropertyKey_AverageBitRate : @(currentMbps * 1000000)
    };
    if (VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)props) ||
        VTCompressionSessionPrepareToEncodeFrames(encoder))
        fail(@"Encoder setup failed");
}

// Never mutate a ScreenCaptureKit surface. Reuse the encoder's buffers
// so a frame remains valid while VideoToolbox encodes it asynchronously.
static CVPixelBufferRef copyWindow(CVPixelBufferRef image) {
    CVPixelBufferPoolRef pool = VTCompressionSessionGetPixelBufferPool(encoder);
    CVPixelBufferRef copy = NULL;
    if (!pool || CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &copy))
        return NULL;
    if (CVPixelBufferGetPixelFormatType(image) != kCVPixelFormatType_32BGRA ||
        CVPixelBufferGetPixelFormatType(copy) != kCVPixelFormatType_32BGRA ||
        CVPixelBufferGetWidth(copy) != CVPixelBufferGetWidth(image) ||
        CVPixelBufferGetHeight(copy) != CVPixelBufferGetHeight(image) ||
        CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly))
        goto failed;
    if (CVPixelBufferLockBaseAddress(copy, 0)) {
        CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
        goto failed;
    }
    size_t srcStride = CVPixelBufferGetBytesPerRow(image), dstStride = CVPixelBufferGetBytesPerRow(copy);
    const uint8_t *src = CVPixelBufferGetBaseAddress(image);
    uint8_t *dst = CVPixelBufferGetBaseAddress(copy);
    if (srcStride == dstStride)
        memcpy(dst, src, srcStride * encodedHeight);
    else
        for (int y = 0; y < encodedHeight; y++)
            memcpy(dst + y * dstStride, src + y * srcStride, encodedWidth * 4);
    squareCorners(dst, dstStride, encodedWidth, encodedHeight);
    CVPixelBufferUnlockBaseAddress(copy, 0);
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
    CVBufferPropagateAttachments(image, copy);
    return copy;
failed:
    CVPixelBufferRelease(copy);
    return NULL;
}

// Low-pass only under sustained overload. Keep the original raster and
// mapping, including for fixed-size peers. The two transfers are synchronous
// on the encoder queue. The encoder retains its own output pool surface.
static CVPixelBufferRef filteredImage(CVPixelBufferRef source, int level) {
    if (!level)
        return NULL;
    static VTPixelTransferSessionRef transfer;
    static CVPixelBufferRef small;
    static CVPixelBufferPoolRef pool;
    static int width, height, previous;
    static OSType format;
    int w = (int)CVPixelBufferGetWidth(source), h = (int)CVPixelBufferGetHeight(source);
    OSType type = CVPixelBufferGetPixelFormatType(source);
    if (!transfer && VTPixelTransferSessionCreate(NULL, &transfer))
        return NULL;
    if (!pool || previous != level || width != w || height != h || format != type) {
        CVPixelBufferPoolRelease(pool);
        CVPixelBufferRelease(small);
        small = NULL;
        pool = NULL;
        NSDictionary *attrs = @{(__bridge id)kCVPixelBufferIOSurfacePropertiesKey : @{}};
        int sw = MAX(2, (w >> level) & ~1), sh = MAX(2, (h >> level) & ~1);
        if (CVPixelBufferCreate(NULL, sw, sh, type, (__bridge CFDictionaryRef)attrs, &small))
            return NULL;
        NSDictionary *output = @{
            (__bridge id)kCVPixelBufferWidthKey : @(w),
            (__bridge id)kCVPixelBufferHeightKey : @(h),
            (__bridge id)kCVPixelBufferPixelFormatTypeKey : @(type),
            (__bridge id)kCVPixelBufferIOSurfacePropertiesKey : @{}
        };
        if (CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)output, &pool))
            return NULL;
        width = w;
        height = h;
        format = type;
        previous = level;
    }
    CVPixelBufferRef result = NULL;
    if (VTPixelTransferSessionTransferImage(transfer, source, small) ||
        CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &result))
        return NULL;
    if (VTPixelTransferSessionTransferImage(transfer, small, result)) {
        CVPixelBufferRelease(result);
        return NULL;
    }
    CVBufferPropagateAttachments(source, result);
    return result;
}

// Coalesce changes while the encoder is busy. Keep the last update even
// when the desktop becomes idle and ScreenCaptureKit stops sending frames.
static dispatch_queue_t encodeQueue;
static CMSampleBufferRef pending;
static uint64_t pendingGeometry, stillGeometry;
static double lastSubmission;
static bool pendingMotion;

// ScreenCaptureKit stops on the last change, which can be the most
// quantized frame of a scroll. Give inter prediction a few chances to
// refine it. Only the serial encoder queue owns this extra surface.
static CVPixelBufferRef still;
static uint64_t generation;
static CMTime lastPTS;

static void encodeImage(CVPixelBufferRef image, CMTime pts, uint64_t geometry) {
    // A delayed capture may have been sampled just before an idle refresh.
    if (CMTIME_IS_VALID(lastPTS) && CMTimeCompare(pts, lastPTS) <= 0)
        pts = CMTimeAdd(lastPTS, CMTimeMake(1, 1000000));
    lastPTS = pts;
    if (VTCompressionSessionEncodeFrame(encoder, image, pts, kCMTimeInvalid, NULL, (void *)(uintptr_t)geometry, NULL))
        frostlightExit(2);
}

static void refine(uint64_t version, int remaining, int64_t originalPTS) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC), encodeQueue, ^{
        if (version != generation)
            return;
        // Never queue behind real traffic or wait for a slot.
        bool busy;
        @synchronized(encodeQueue) {
            busy = pending != NULL;
        }
        bool ready = !busy && !outstanding && !dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW);
        // Zero requests the first native submission. A positive timestamp
        // waits for actual encoder output, since VT can drop a submission.
        bool filtered = originalPTS == 0 || (originalPTS > 0 && sentPTS < originalPTS);
        Refinement action = refineAction(busy, ready, filtered);
        if (action == RetryOriginal) {
            refine(version, remaining, originalPTS);
            return;
        }
        if (action == SendOriginal) {
            CMTime pts = CMTimeAdd(lastPTS, CMTimeMake(1, 20));
            if (filtered)
                pts = CMTimeMaximum(pts, CMClockGetTime(CMClockGetHostTimeClock()));
            encodeImage(still, pts, stillGeometry);
            if (filtered) {
                refine(version, remaining, originalPTS ?: CMTimeConvertScale(lastPTS, 1000000, 0).value);
                return;
            }
            if (remaining > 1) {
                refine(version, remaining - 1, -1);
                return;
            }
        }
        CVPixelBufferRelease(still);
        still = NULL;
    });
}

// The input mapping changes on AppKit before ScreenCaptureKit applies a
// filter/resize. Never label queued old-size or same-size pre-change buffers
// with the new mapping. Geometry zero is displayable but cannot accept presses.
static __weak SCStream *mappedStream;
static CMTime mappedSince;
static uint64_t mappedGeneration;
static size_t mappedWidth, mappedHeight;
static bool filterTransition;
static CMTime filterReadySince;

static void publishMapping(SCStream *source, size_t width, size_t height) {
    @synchronized(encodeQueue) {
        if (filterTransition) {
            filterTransition = false;
            filterReadySince = CMClockGetTime(CMClockGetHostTimeClock());
        }
        uint64_t current = frostlightGeometry();
        if (mappedStream == source && mappedGeneration == current &&
            mappedWidth == width && mappedHeight == height)
            return;
        mappedSince = CMClockGetTime(CMClockGetHostTimeClock());
        mappedGeneration = current;
        mappedStream = source;
        mappedWidth = width;
        mappedHeight = height;
    }
}

static void submit(SCStream *source, CMSampleBufferRef sample) {
    double delay;
    @synchronized(encodeQueue) {
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        if (filterTransition ||
            (CMTIME_IS_VALID(filterReadySince) && CMTIME_IS_NUMERIC(pts) &&
             CMTimeCompare(pts, filterReadySince) < 0))
            return;
        CMSampleBufferRef old = pending;
        pending = (CMSampleBufferRef)CFRetain(sample);
        CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
        // Detect motion before pacing coalesces adjacent capture timestamps.
        static CMTime previousCapture;
        pendingMotion = CMTIME_IS_VALID(previousCapture) &&
                        CMTimeGetSeconds(CMTimeSubtract(pts, previousCapture)) < 0.05;
        previousCapture = pts;
        pendingGeometry = source == mappedStream && CMTIME_IS_NUMERIC(pts) &&
                                  CMTimeCompare(pts, mappedSince) >= 0 &&
                                  CVPixelBufferGetWidth(image) == mappedWidth &&
                                  CVPixelBufferGetHeight(image) == mappedHeight
                              ? mappedGeneration : 0;
        if (old) {
            CFRelease(old);
            return;
        }
        // Keep one replaceable sample. A timer delivers the final change even
        // when the display becomes idle before the next permitted submission.
        int fps = targetFPS;
        delay = frameDelay(fps, lastSubmission, CACurrentMediaTime());
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(delay * NSEC_PER_SEC)), encodeQueue, ^{
        dispatch_semaphore_wait(slots, DISPATCH_TIME_FOREVER);
        CMSampleBufferRef next;
        uint64_t geometry;
        bool moving;
        @synchronized(encodeQueue) {
            next = pending;
            geometry = pendingGeometry;
            moving = pendingMotion;
            pending = NULL;
            lastSubmission = CACurrentMediaTime();
        }
        CVPixelBufferRef image = CMSampleBufferGetImageBuffer(next);
        setupEncoder((int)CVPixelBufferGetWidth(image), (int)CVPixelBufferGetHeight(image), !targetID);
        updateRate();
        CVPixelBufferRef copy = targetID ? NULL : copyWindow(image);
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(next);
        generation++;
        CVPixelBufferRelease(still);
        still = NULL;
        static bool spatialFiltering;
        if (!moving) {
            CMTime start = CMTIME_IS_VALID(lastPTS) && CMTimeCompare(pts, lastPTS) <= 0
                               ? CMTimeAdd(lastPTS, CMTimeMake(1, 1000000))
                               : pts;
            burstStartPTS = CMTimeConvertScale(start, 1000000, 0).value;
            burstBytes = 0;
        }
        int filterLevel =
            spatialFilterLevel(spatialLevel, moving, &spatialFiltering, burstBytes, ceilingMbps);
        CVPixelBufferRef filtered = filteredImage(copy ?: image, filterLevel);
        encodeImage(filtered ?: copy ?: image, pts, geometry);
        if (moving) {
            still = CVPixelBufferRetain(copy ?: image);
            stillGeometry = geometry;
            refine(generation, filtered ? 3 : 4, filtered ? 0 : -1);
        }
        CVPixelBufferRelease(filtered);
        if (copy)
            CVPixelBufferRelease(copy);
        CFRelease(next);
    });
}

static void captureStopped(SCStream *, NSError *);

@interface Capture : NSObject <SCStreamOutput, SCStreamDelegate>
@end
@implementation Capture

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    captureStopped(stream, error);
}

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sample
                   ofType:(SCStreamOutputType)type {
    if (type == SCStreamOutputTypeAudio) {
        captureAudio(sample);
        return;
    }
    NSArray *info = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (image && [info.firstObject[SCStreamFrameInfoStatus] integerValue] == SCFrameStatusComplete)
        submit(stream, sample);
}

@end
static Capture *sink;
static SCStream *stream;
static SCStreamConfiguration *config;
static bool started, updating;
static double lastResize;
static int requestedWidth, requestedHeight;

static CGRect groupSource;
static SCContentFilter *pendingFilter;

static void updateSize(void) {
    if (!started || updating)
        return;
    if (pendingFilter) {
        updating = true;
        SCContentFilter *filter = pendingFilter;
        pendingFilter = nil;
        [stream updateContentFilter:filter
                  completionHandler:^(NSError *error) {
                      dispatch_async(dispatch_get_main_queue(), ^{
                          if (error)
                              fail(error.localizedDescription);
                          updating = false;
                          updateSize();
                      });
                  }];
        return;
    }
    CGRect source = targetID ? config.sourceRect : (CGRect){CGPointZero, inputBounds(0).size};
    if (!CGRectIsEmpty(groupSource))
        source = groupSource;
    if (config.width == (size_t)requestedWidth && config.height == (size_t)requestedHeight &&
        CGRectEqualToRect(config.sourceRect, source)) {
        // updateGroup and resizeCapture may run in the same AppKit turn.
        // Recheck after both and after the final asynchronous completion.
        dispatch_async(dispatch_get_main_queue(), ^{
            if (started && !updating && !pendingFilter)
                publishMapping(stream, config.width, config.height);
        });
        return;
    }
    updating = true;
    if (!targetID)
        config.sourceRect = source;
    config.width = requestedWidth;
    config.height = requestedHeight;
    SCStream *current = stream;
    [current updateConfiguration:config
               completionHandler:^(NSError *error) {
                   dispatch_async(dispatch_get_main_queue(), ^{
                       if (current != stream)
                           return;
                       if (error) {
                           captureStopped(current, error);
                           return;
                       }
                       updating = false;
                       updateSize();
                   });
               }];
}

void updateGroup(SCContentFilter *filter, CGRect source) {
    if (filter) {
        pendingFilter = filter;
        @synchronized(encodeQueue) {
            filterTransition = true;
        }
    }
    groupSource = source;
    updateSize();
}

void resizeCapture(int width, int height) {
    lastResize = CACurrentMediaTime();
    requestedWidth = width;
    requestedHeight = height;
    updateSize();
}

// A display can disappear between enumeration, start and the next watchdog
// tick. Do not turn an explicit stop or a permission denial into a retry.
static bool retryDisplayError(NSError *error) {
    if ([error.domain isEqualToString:SCStreamErrorDomain]) {
        switch (error.code) {
        case SCStreamErrorUserStopped:
        case SCStreamErrorUserDeclined:
        case SCStreamErrorMissingEntitlements:
            return false;
        case SCStreamErrorNoDisplayList:
        case SCStreamErrorNoCaptureSource:
            return retryMainMirror();
        }
    }
    return !mainMirrorReady() && retryMainMirror();
}

static void beginCapture(SCContentFilter *filter) {
    sink = [Capture new];
    stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:sink];
    NSError *error = nil;
    dispatch_queue_t queue = dispatch_queue_create("frostlight.video", DISPATCH_QUEUE_SERIAL);
    if (![stream addStreamOutput:sink
                            type:SCStreamOutputTypeScreen
              sampleHandlerQueue:queue
                           error:&error])
        fail(error.localizedDescription);
    if (config.capturesAudio &&
        ![stream addStreamOutput:sink
                            type:SCStreamOutputTypeAudio
              sampleHandlerQueue:dispatch_queue_create("frostlight.audio", DISPATCH_QUEUE_SERIAL)
                           error:&error])
        fail(error.localizedDescription);
    if (!pendingFilter)
        publishMapping(stream, config.width, config.height);
    SCStream *current = stream;
    [current startCaptureWithCompletionHandler:^(NSError *err) {
        if (err && retryDisplayError(err))
            return;
        if (err && err.code == 1003 && [err.domain isEqualToString:@"CoreGraphicsErrorDomain"])
            fail(@"macOS could not start display capture. Wake the display or try --virtual.");
        if (err)
            fail(err.localizedDescription);
        dispatch_async(dispatch_get_main_queue(), ^{
            if (current != stream)
                return;
            started = true;
            updateSize();
        });
    }];
}

// Virtual displays can take a few refresh cycles to appear in ScreenCaptureKit.
static void findDisplay(int retries) {
    CGDirectDisplayID screen = targetID;
    void (^found)(SCShareableContent *, NSError *) = ^(SCShareableContent *content, NSError *error) {
        if (error && retryDisplayError(error))
            return;
        if (error)
            fail(error.localizedDescription);
        for (SCDisplay *display in content.displays) {
            if (display.displayID == screen) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    beginCapture([[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]]);
                });
                return;
            }
        }
        if (!retries && retryMainMirror())
            return;
        if (!retries)
            fail(CGDisplayIsAsleep(screen)
                     ? @"Mac display is asleep. Wake it or use frostlight’s Open a virtual display action."
                     : @"macOS could not capture this display. Reconnect or try --virtual.");
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 150 * NSEC_PER_MSEC), dispatch_get_main_queue(),
                       ^{
                           findDisplay(retries - 1);
                       });
    };
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:YES
                                                 completionHandler:found];
}

// Changing a virtual mode can briefly remove the display from ScreenCaptureKit.
// Reacquire that display once without replacing the session, input or encoder.
static void captureStopped(SCStream *stopped, NSError *error) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (stream != stopped || retryDisplayError(error))
            return;
        CGDirectDisplayID display = targetID ?: onlineMainDisplay();
        if (display && CGDisplayIsAsleep(display))
            fail(@"Mac display is asleep. Wake it to resume capture.");
        // A closed window can stop the stream before the geometry timer fires.
        if (!targetID)
            trackWindow();
        if (!targetID || error.code != -3815 || CACurrentMediaTime() - lastResize > 2.0 || !lastResize)
            fail(error.localizedDescription);
        lastResize = 0;
        started = updating = false;
        stream = nil;
        config.width = requestedWidth;
        config.height = requestedHeight;
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 200 * NSEC_PER_MSEC), dispatch_get_main_queue(),
                       ^{
                           findDisplay(15);
                       });
    });
}

static void startEncoder(int width, int height, int mbps, bool window) {
    credits = dispatch_semaphore_create(FRAME_CREDITS);
    slots = dispatch_semaphore_create(3);
    currentMbps = mbps;
    ceilingMbps = mbps;
    feedback = initialRate(mbps);
    targetFPS = 60;
    setupEncoder(width, height, window);
}

static void configureVideo(int width, int height, int mbps, BOOL showCursor, BOOL audio) {
    encodeQueue = dispatch_queue_create("frostlight.encoder", DISPATCH_QUEUE_SERIAL);
    startEncoder(width, height, mbps, !targetID);
    requestedWidth = width;
    requestedHeight = height;
    config = [SCStreamConfiguration new];
    config.width = width;
    config.height = height;
    config.minimumFrameInterval = CMTimeMake(1, 60);
    config.queueDepth = 3;
    config.captureResolution = SCCaptureResolutionBest;
    config.showsCursor = showCursor;
    config.colorSpaceName = kCGColorSpaceSRGB;
    if (audio && prepareAudio()) {
        config.capturesAudio = YES;
        config.sampleRate = AUDIO_RATE;
        config.channelCount = 2;
        config.excludesCurrentProcessAudio = YES;
    }
    config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
}

void startWindowVideo(SCWindow *target, int width, int height, int rate, bool showCursor) {
    configureVideo(width, height, rate, showCursor, YES);
    config.ignoreShadowsSingleWindow = YES;
    config.ignoreShadowsDisplay = YES;
    config.ignoreGlobalClipDisplay = YES;
    config.includeChildWindows = YES;
    // Child popovers can extend the capture beyond the window. Keep the
    // video in the same point coordinates as input, including after resize.
    config.sourceRect = (CGRect){CGPointZero, target.frame.size};
    // Preserve the window mask until the corners have been filled.
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    beginCapture([[SCContentFilter alloc] initWithDesktopIndependentWindow:target]);
}

void startVideo(CGDirectDisplayID screen, int width, int height, int mbps, BOOL showCursor, BOOL audio) {
    targetID = screen;
    configureVideo(width, height, mbps, showCursor, audio);
    config.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
    // CoreGraphics still lists a sleeping monitor, but ScreenCaptureKit
    // can omit it until the display wakes. Request activity once per session.
    bool asleep = CGDisplayIsAsleep(screen);
    if (asleep) {
        IOPMAssertionID activity = kIOPMNullAssertionID;
        IOPMAssertionDeclareUserActivity(CFSTR("frostlight remote desktop connection"), kIOPMUserActiveRemote,
                                         &activity);
    }
    findDisplay(asleep ? 35 : 10);
}

// Direct encoder benchmark. Optional synthetic Opus, no desktop or input.
void frostlightPattern(int w, int h, int rate) {
    @autoreleasepool {
        sendGreeting(w, h, false, CGSizeMake(w, h));
        startEncoder(w, h, rate, false);
        startReader(0, false);
        if (patternAudio)
            startPatternAudio();
        CVPixelBufferPoolRef pool = NULL;
        NSDictionary *attrs = @{
            (__bridge id)kCVPixelBufferWidthKey : @(w),
            (__bridge id)kCVPixelBufferHeightKey : @(h),
            (__bridge id)
            kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (__bridge id)kCVPixelBufferIOSurfacePropertiesKey : @{}
        };
        if (CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)attrs, &pool))
            fail(@"Cannot allocate pattern pool");
        double start = CACurrentMediaTime();
        double next = start;
        for (int64_t i = 0;; i++) {
            double wait = (targetMbps ? next : start + i / 60.) - CACurrentMediaTime();
            if (wait > 0)
                [NSThread sleepForTimeInterval:wait];
            dispatch_semaphore_wait(slots, DISPATCH_TIME_FOREVER);
            if (targetMbps) {
                // Sample the original 60 Hz scene at wall time. Skip missed
                // ticks after backpressure rather than replaying a stale burst.
                double now = CACurrentMediaTime();
                i = MAX(i, (int64_t)((now - start) * 60. + 0.5));
                double period = 1. / targetFPS;
                next = (now - next > period ? now : next) + period;
                updateRate();
            } else {
                next = start + (i + 1) / 60.;
            }
            CVPixelBufferRef frame = NULL;
            if (CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &frame) ||
                CVPixelBufferLockBaseAddress(frame, 0))
                fail(@"Cannot allocate pattern");
            uint8_t *pixels = CVPixelBufferGetBaseAddressOfPlane(frame, 0);
            size_t pitch = CVPixelBufferGetBytesPerRowOfPlane(frame, 0);
            for (int y = 0; y < h; y++) {
                uint8_t *row = pixels + y * pitch;
                memset(row, 32, w);
                int offset = (i * 7 + y / 20 * 19) % 96;
                for (int x = offset; x + 48 < w; x += 96)
                    memset(row + x, y % 20 < 14 ? 205 : 32, 48);
            }
            memset(CVPixelBufferGetBaseAddressOfPlane(frame, 1), 128,
                   CVPixelBufferGetBytesPerRowOfPlane(frame, 1) * h / 2);
            CVPixelBufferUnlockBaseAddress(frame, 0);
            CVPixelBufferRef filtered = filteredImage(frame, spatialLevel);
            OSStatus status = VTCompressionSessionEncodeFrame(encoder, filtered ?: frame, CMTimeMake(i, 60),
                                                              kCMTimeInvalid, NULL, (void *)(uintptr_t)frostlightGeometry(), NULL);
            CVPixelBufferRelease(filtered);
            CFRelease(frame);
            if (status)
                fail(@"Pattern encode failed");
        }
    }
}
