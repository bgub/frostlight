#import "Host.h"
#import "DisplayPolicy.h"
#include <stdatomic.h>

#import <QuartzCore/QuartzCore.h>

unsigned frostlightStatus(void) {
    return CGPreflightScreenCaptureAccess() | (CGPreflightPostEventAccess() << 1) |
           (AXIsProcessTrusted() << 2);
}

void sendPacket(NSData *packet) { frostlightSend(packet.bytes, packet.length); }

void sendRecord(uint32_t kind, const void *bytes, size_t length) {
    frostlightRecord(kind, bytes, length);
}

void sendGreeting(int width, int height, bool allowed, CGSize points) {
    NSString *line = [NSString stringWithFormat:@"READY %d %d %d %d %d\n", width, height, allowed,
                                                (int)points.width, (int)points.height];
    sendPacket([line dataUsingEncoding:NSUTF8StringEncoding]);
}

void startReader(CGDirectDisplayID screen, bool allowed) {
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
        frostlightRead(screen, allowed);
    });
}

_Noreturn void fail(NSString *reason) {
    privacyStop();
    NSString *line = [NSString stringWithFormat:@"ERROR %@\n", reason];
    sendPacket([line dataUsingEncoding:NSUTF8StringEncoding]);
    frostlightExit(1);
}

__attribute__((weak_import))
@interface CGVirtualDisplayDescriptor : NSObject
@property NSString *name;
@property unsigned vendorID, productID, serialNum, maxPixelsWide, maxPixelsHigh;
@property CGSize sizeInMillimeters;
@property dispatch_queue_t queue;
@end
__attribute__((weak_import))
@interface CGVirtualDisplaySettings : NSObject
@property NSArray *modes;
@property unsigned hiDPI;
@end
__attribute__((weak_import))
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned)width height:(unsigned)height refreshRate:(double)hz;
@end
__attribute__((weak_import))
@interface CGVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@property(readonly) CGDirectDisplayID displayID;
@end

static CGVirtualDisplay *monitor;
static CGDirectDisplayID screen;
static int width, height;

static BOOL canResize;

static BOOL applyMode(int width, int height) {
    CGVirtualDisplaySettings *settings = [CGVirtualDisplaySettings new];
    settings.hiDPI = 1;
    settings.modes = @[ [[CGVirtualDisplayMode alloc] initWithWidth:width / 2
                                                             height:height / 2
                                                        refreshRate:60] ];
    return [monitor applySettings:settings];
}

void requestResize(int w, int h) {
    if (!frostlightControlsReady() || resizeWindow(w, h) || !canResize)
        return;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || (width == w && height == h))
            return;
        if (!applyMode(w, h))
            return;
        frostlightGeometryChanged();
        width = w;
        height = h;
        resizeCapture(w, h);
    });
}

static bool createDisplay(unsigned serial, NSString *name) {
    if (![CGVirtualDisplayDescriptor class] || ![CGVirtualDisplay class] ||
        ![CGVirtualDisplayMode class] || ![CGVirtualDisplaySettings class])
        return false;
    CGVirtualDisplayDescriptor *d = [CGVirtualDisplayDescriptor new];
    d.name = name;
    d.queue = dispatch_get_main_queue();
    d.vendorID = 0x6267;
    d.productID = 1;
    d.serialNum = serial;
    d.maxPixelsWide = MAX_DIMENSION;
    d.maxPixelsHigh = MAX_DIMENSION;
    d.sizeInMillimeters = CGSizeMake(width * 0.115, height * 0.115);
    monitor = [[CGVirtualDisplay alloc] initWithDescriptor:d];
    if (!applyMode(width, height))
        return false;
    screen = monitor.displayID;
    return screen != kCGNullDirectDisplay;
}

static bool isPrimary(CGDirectDisplayID id) {
    return CGDisplayIsMain(id) && CGDisplayIsOnline(id);
}

CGDirectDisplayID onlineMainDisplay(void) {
    // Apple Screen Sharing can leave CGMainDisplayID pointing at the
    // offline persistent monitor for the entire lifetime of the share.
    CGDirectDisplayID ids[32];
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(32, ids, &count) != kCGErrorSuccess)
        return 0;
    return uniquePrimary(ids, count, isPrimary);
}

// Keep the desktop independent of individual capture and SSH sessions.
// Translate the other displays as a group, preserving their relative positions.
static bool makePrimary(void) {
    if (!CGDisplayIsOnline(screen) || !CGDisplayIsActive(screen))
        return false;
    if (CGDisplayIsMain(screen))
        return true;
    CGDirectDisplayID displays[32];
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(32, displays, &count) || !count)
        return false;
    CGRect desktop = CGDisplayBounds(screen);
    CGFloat left = 0;
    for (uint32_t i = 0; i < count; i++) {
        if (displays[i] != screen)
            left = MIN(left, CGDisplayBounds(displays[i]).origin.x);
    }
    CGDisplayConfigRef config;
    if (CGBeginDisplayConfiguration(&config))
        return false;
    for (uint32_t i = 0; i < count; i++) {
        CGDirectDisplayID id = displays[i];
        if (CGDisplayMirrorsDisplay(id))
            continue;
        CGPoint origin = CGDisplayBounds(id).origin;
        if (id == screen)
            origin = CGPointZero;
        else
            origin.x += desktop.size.width - left;
        if (CGConfigureDisplayOrigin(config, id, origin.x, origin.y)) {
            CGCancelDisplayConfiguration(config);
            return false;
        }
    }
    return CGCompleteDisplayConfiguration(config, kCGConfigureForAppOnly) == kCGErrorSuccess;
}

// Screen Sharing takes our persistent display offline. Don't fight its
// layout or let launchd replace our agent during an Apple share.
static bool appleShareOnline(void) {
    CGDirectDisplayID ids[32];
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(32, ids, &count) != kCGErrorSuccess)
        return false;
    for (uint32_t i = 0; i < count; i++) {
        if (appleShareDisplay(CGDisplayVendorNumber(ids[i]), CGDisplayModelNumber(ids[i])))
            return true;
    }
    return false;
}

bool frostlightDesktop(int w, int h) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        installReopenHandler();
        width = w;
        height = h;
        __block DesktopWatch watch = {0};
        __block bool sleeping = false;
        NSNotificationCenter *events = NSWorkspace.sharedWorkspace.notificationCenter;
        [events addObserverForName:NSWorkspaceScreensDidSleepNotification
                            object:nil
                             queue:NSOperationQueue.mainQueue
                        usingBlock:^(NSNotification *note __unused) {
                            sleeping = true;
                        }];
        [events addObserverForName:NSWorkspaceScreensDidWakeNotification
                            object:nil
                             queue:NSOperationQueue.mainQueue
                        usingBlock:^(NSNotification *note __unused) {
                            sleeping = false;
                            watch = (DesktopWatch){.settling = 3};
                        }];
        void (^check)(NSTimer *) = ^(NSTimer *timer __unused) {
            CGDirectDisplayID primary = onlineMainDisplay();
            // Also cover a launch while already asleep, before observing notifications.
            if (desktopPaused(&watch, sleeping || (primary && CGDisplayIsAsleep(primary)) ||
                                           appleShareOnline()))
                return;
            if (!screen && !createDisplay(45, @"frostlight Desktop"))
                monitor = nil;
            if (desktopFailed(&watch, screen && makePrimary()))
                exit(1);
        };
        check(nil);
        [NSTimer scheduledTimerWithTimeInterval:1 repeats:YES block:check];
        [NSApp run];
        return true;
    }
}

static NSWindow *testWindow;

static void animate(void) {
    for (NSScreen *s in NSScreen.screens) {
        if ([s.deviceDescription[@"NSScreenNumber"] unsignedIntValue] != screen)
            continue;
        testWindow = [[NSWindow alloc] initWithContentRect:s.frame
                                                 styleMask:NSWindowStyleMaskBorderless
                                                   backing:NSBackingStoreBuffered
                                                     defer:NO];
        testWindow.backgroundColor = [NSColor colorWithWhite:0.12 alpha:1];
        NSView *view = testWindow.contentView;
        for (int i = 0; i < 50; i++) {
            NSTextField *label =
                [NSTextField labelWithString:@"frostlight    The quick brown fox jumps over the lazy dog   "
                                             @"0123456789    |    macOS → Linux"];
            label.font = [NSFont monospacedSystemFontOfSize:16 weight:NSFontWeightRegular];
            label.textColor = [NSColor systemTealColor];
            label.frame = NSMakeRect(0, i * 22, 950, 22);
            [view addSubview:label];
        }
        [testWindow orderFrontRegardless];
        void (^scroll)(NSTimer *) = ^(NSTimer *timer __unused) {
            CGFloat x = -220 - 210 * sin(CACurrentMediaTime() * 3);
            [view setBoundsOrigin:NSMakePoint(x, 0)];
        };
        [NSTimer scheduledTimerWithTimeInterval:1. / 60 repeats:YES block:scroll];
        return;
    }
}

// Immutable after session startup. The input reader runs off the main queue.
static MainTarget boundMain;
static atomic_bool switching;

static MainTarget currentMain(void) {
    // The input path only needs to confirm the already-bound display.
    CGDirectDisplayID id = boundMain.id ? boundMain.id : onlineMainDisplay();
    if (!id || !isPrimary(id))
        return (MainTarget){0};
    CGRect bounds = CGDisplayBounds(id);
    if (CGRectIsEmpty(bounds) || bounds.origin.x != 0 || bounds.origin.y != 0)
        return (MainTarget){0};
    return (MainTarget){id, (int)bounds.size.width, (int)bounds.size.height};
}

bool mainMirrorReady(void) {
    return !boundMain.id || (!atomic_load(&switching) && sameMain(boundMain, currentMain()) &&
                            CGDisplayIsActive(boundMain.id) && !CGDisplayIsAsleep(boundMain.id));
}

// ACKs and input arrive on the same serial reader. Older viewers can
// send input before they have decoded a single frame of the new display.
static bool receivedFrame;

void mainFrameAcknowledged(void) { receivedFrame = true; }

InputAction mainInputAction(uint8_t kind, int down) {
    static bool positioned;
    if (!boundMain.id)
        return PostInput;
    return mainAction(receivedFrame, mainMirrorReady(), &positioned, kind, down);
}

// Stop reading commands. The reader releases held keys/buttons and exits.
// EOF triggers a fresh greeting in the same viewer.
bool retryMainMirror(void) {
    if (!boundMain.id)
        return false;
    if (!atomic_exchange(&switching, true))
        frostlightReconnect();
    return true;
}

static void watchMain(void) {
    __block unsigned misses = 0;
    // Give the initial user-activity assertion time to wake the selected
    // monitor. A different primary should still be followed immediately.
    double wakeDeadline = CACurrentMediaTime() + 5;
    [NSTimer scheduledTimerWithTimeInterval:0.25
                                    repeats:YES
                                      block:^(NSTimer *timer) {
                                          bool matches = CACurrentMediaTime() < wakeDeadline
                                                             ? sameMain(boundMain, currentMain())
                                                             : mainMirrorReady();
                                          if (mainChanged(&misses, matches)) {
                                              [timer invalidate];
                                              retryMainMirror();
                                          }
                                      }];
}

void frostlightStart(bool mainDisplay, bool bench, int w, int h, int bitrate, bool audio,
                     bool inputAllowed, bool privateMode) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        installReopenHandler();
        width = w;
        height = h;
        canResize = !mainDisplay && !bench;
        if (privateMode) {
            if (bench)
                fail(@"Privacy mode is not supported in benchmark mode");
            NSString *error = nil;
            reservePrivacy();
            if (!privacyPreflight(NULL, &error))
                fail(error ?: @"Privacy mode unavailable");
        } else if (!bench && privacySessionLocked()) {
            fail(@"macOS could not start display capture. Wake and unlock the Mac to stream the desktop.");
        } else if (!bench && (inputAllowed || !mainDisplay)) {
            requireOrdinaryLease();
        }
        if (mainDisplay) {
            // A hotplug can briefly leave CoreGraphics with no main display,
            // even before the first greeting (when the viewer cannot retry yet).
            for (int attempt = 0; attempt < 40; attempt++) {
                boundMain = currentMain();
                if (boundMain.id)
                    break;
                [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
            }
            if (!boundMain.id)
                fail(@"macOS could not start display capture. Wake the display or wait for reconnection.");
            screen = boundMain.id;
            // Fit portrait replacements too, without exceeding the decoder limit.
            if (!mainSize(boundMain, MAX_DIMENSION, &width, &height))
                fail(@"Unsupported main display geometry");
            if (privateMode) {
                NSString *error = nil;
                if (!privacyActivate(boundMain.id, 0, &error))
                    fail(error ?: @"Privacy mode unavailable");
            }
            watchMain();
        } else if (!createDisplay(bench ? 43 : 44, @"frostlight")) {
            fail(@"Virtual display unavailable");
        } else if (privateMode) {
            for (int attempt = 0; attempt < 25; attempt++) {
                if (CGDisplayIsOnline(screen) && CGDisplayIsActive(screen) &&
                    !CGRectIsEmpty(CGDisplayBounds(screen)))
                    break;
                [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
            }
            NSString *error = nil;
            if (!privacyActivate(screen, screen, &error))
                fail(error ?: @"Privacy mode unavailable");
        }
        bool control = inputAllowed && !bench;
        CGSize points = mainDisplay ? CGSizeMake(boundMain.width, boundMain.height)
                                    : CGDisplayBounds(screen).size;
        sendGreeting(width, height, control, points);
        if (inputAllowed || bench)
            watchCursor(bench, screen);
        void (^begin)(void) = ^{
            if (bench)
                animate();
            startVideo(screen, width, height, bitrate, !inputAllowed, audio && !bench);
            startReader(screen, control);
        };
        // Only a newly attached monitor needs time to appear in NSScreen.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, monitor ? 150 * NSEC_PER_MSEC : 0),
                       dispatch_get_main_queue(), begin);
        [NSApp run];
    }
}
