#import "Host.h"
#import "PrivacyChannel.h"
#include <libproc.h>
#include <poll.h>
#include <os/log.h>
#import "WindowGeometry.h"
#import <QuartzCore/QuartzCore.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

typedef void (*LockScreenFn)(void);

static LockScreenFn resolveLockFunction(void) {
    static LockScreenFn fn = NULL;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *handle = dlopen(
            "/System/Library/PrivateFrameworks/login.framework/Versions/Current/login", RTLD_LAZY);
        if (!handle)
            handle = dlopen("/System/Library/PrivateFrameworks/login.framework/login", RTLD_LAZY);
        if (handle)
            fn = (LockScreenFn)dlsym(handle, "SACLockScreenImmediate");
    });
    return fn;
}

static LockObservation observeLock(void) {
    NSDictionary *dict = CFBridgingRelease(CGSessionCopyCurrentDictionary());
    id value = dict[@"CGSSessionScreenIsLocked"];
    if (![value isKindOfClass:NSNumber.class])
        return LockUnknown;
    return [value boolValue] ? LockConfirmed : LockUnlocked;
}

bool privacySessionLocked(void) { return observeLock() == LockConfirmed; }

void requestPrivacyLock(void) {
    LockScreenFn lockFn = resolveLockFunction();
    if (lockFn && !privacySessionLocked())
        lockFn();
}

// Borderless opaque curtain window covering a physical monitor without stealing
// keyboard/window focus from the virtual display session.
@interface FrostlightCurtainWindow : NSWindow
@end

@implementation FrostlightCurtainWindow
- (BOOL)canBecomeKeyWindow {
    return NO;
}
- (BOOL)canBecomeMainWindow {
    return NO;
}
- (NSRect)constrainFrameRect:(NSRect)frameRect toScreen:(NSScreen *)screen __unused {
    return frameRect;
}
@end

static PrivacyLifecycle gLifecycle;
static PrivacyInputTracker gInputTracker;
static PrivacyCurtainPlan gActivePlan;
static CGDirectDisplayID gRequiredTargetID;
static CGDirectDisplayID gSessionVirtualID;

static CFMachPortRef gEventTap;
static CFRunLoopSourceRef gTapRunLoopSource;
static NSMutableDictionary<NSNumber *, NSWindow *> *gCurtains;
static NSTimer *gWatchdog;
static NSMutableArray<id> *gObservers;
static dispatch_source_t gSignals[3];
static bool gDisplayCallbackRegistered;
static dispatch_source_t workerChannel;
static double lastWorkerPulse;

static size_t snapshotDisplays(PrivacyDisplay *out, size_t capacity) {
    CGDirectDisplayID ids[PRIVACY_MAX_DISPLAYS];
    uint32_t count = 0;
    if (capacity > PRIVACY_MAX_DISPLAYS)
        capacity = PRIVACY_MAX_DISPLAYS;
    if (CGGetOnlineDisplayList((uint32_t)capacity, ids, &count) != kCGErrorSuccess || count >= capacity)
        return 0;
    for (uint32_t i = 0; i < count; i++) {
        CGDirectDisplayID id = ids[i];
        out[i] = (PrivacyDisplay){
            .id = id,
            .vendor = CGDisplayVendorNumber(id),
            .product = CGDisplayModelNumber(id),
            .serial = CGDisplaySerialNumber(id),
            .mirrors = CGDisplayMirrorsDisplay(id),
            .online = CGDisplayIsOnline(id),
            .active = CGDisplayIsActive(id),
            .asleep = CGDisplayIsAsleep(id),
            .bounds = CGDisplayBounds(id),
        };
    }
    return count;
}

static NSScreen *screenForDisplay(CGDirectDisplayID displayID) {
    for (NSScreen *s in NSScreen.screens) {
        if ([s.deviceDescription[@"NSScreenNumber"] unsignedIntValue] == displayID)
            return s;
    }
    return nil;
}

static CGRect virtualVisibleRect(CGDirectDisplayID virtualID) {
    NSArray<NSScreen *> *screens = NSScreen.screens;
    if (!screens.count)
        return CGRectZero;
    CGFloat top = CGRectGetMaxY(screens.firstObject.frame);
    NSScreen *screen = screenForDisplay(virtualID);
    if (!screen)
        return CGRectZero;
    return windowCoordinates(screen.visibleFrame, top);
}

static NSString *topologyErrorMessage(PrivacyTopologyStatus status) {
    switch (status) {
    case PrivacyTopologyNoVirtualDisplay:
        return @"Privacy mode requires an active frostlight virtual display. Run "
               @"./scripts/dev/desktop enable on the Mac or use --virtual --private.";
    case PrivacyTopologyTargetIsPhysical:
        return @"Privacy mode cannot mirror a physical display directly. Run "
               @"./scripts/dev/desktop enable on the Mac or use --virtual --private.";
    case PrivacyTopologyMirrorsVirtual:
        return @"Privacy mode requires displays to be extended, not mirrored with the virtual "
               @"display.";
    case PrivacyTopologyInvalidPhysicalBounds:
    case PrivacyTopologyCoverageIncomplete:
        return @"Privacy mode could not verify complete coverage of all physical displays.";
    default:
        return @"Privacy mode display topology check failed.";
    }
}

static void closeAllCurtains(void) {
    for (NSWindow *window in gCurtains.allValues) {
        [window orderOut:nil];
        [window close];
    }
    [gCurtains removeAllObjects];
}

static NSWindow *createCurtainWindow(NSScreen *screen) {
    NSRect frame = screen.frame;
    FrostlightCurtainWindow *window =
        [[FrostlightCurtainWindow alloc] initWithContentRect:frame
                                                   styleMask:NSWindowStyleMaskBorderless
                                                     backing:NSBackingStoreBuffered
                                                       defer:NO];
    window.level = CGWindowLevelForKey(kCGScreenSaverWindowLevelKey);
    window.backgroundColor = NSColor.blackColor;
    window.opaque = YES;
    window.hasShadow = NO;
    window.hidesOnDeactivate = NO;
    window.releasedWhenClosed = NO;
    window.animationBehavior = NSWindowAnimationBehaviorNone;
    window.ignoresMouseEvents = NO;
    window.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                                NSWindowCollectionBehaviorFullScreenAuxiliary |
                                NSWindowCollectionBehaviorStationary |
                                NSWindowCollectionBehaviorIgnoresCycle;

    NSView *root = window.contentView;
    root.wantsLayer = YES;
    root.layer.backgroundColor = CGColorGetConstantColor(kCGColorBlack);

    NSTextField *title = [NSTextField labelWithString:@"frostlight Privacy Mode"];
    title.font = [NSFont systemFontOfSize:22 weight:NSFontWeightMedium];
    title.textColor = [NSColor colorWithWhite:0.42 alpha:1.0];
    title.alignment = NSTextAlignmentCenter;

    NSTextField *detail =
        [NSTextField labelWithString:@"Physical displays are blanked during a remote session."];
    detail.font = [NSFont systemFontOfSize:14 weight:NSFontWeightRegular];
    detail.textColor = [NSColor colorWithWhite:0.32 alpha:1.0];
    detail.alignment = NSTextAlignmentCenter;

    NSTextField *escape = [NSTextField
        labelWithString:@"Press any key or move the mouse to end the session and lock this Mac."];
    escape.font = [NSFont systemFontOfSize:13 weight:NSFontWeightRegular];
    escape.textColor = [NSColor colorWithWhite:0.36 alpha:1.0];
    escape.alignment = NSTextAlignmentCenter;

    NSStackView *stack = [NSStackView stackViewWithViews:@[ title, detail, escape ]];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.alignment = NSLayoutAttributeCenterX;
    stack.spacing = 10;
    stack.translatesAutoresizingMaskIntoConstraints = NO;
    [root addSubview:stack];
    [NSLayoutConstraint activateConstraints:@[
        [stack.centerXAnchor constraintEqualToAnchor:root.centerXAnchor],
        [stack.centerYAnchor constraintEqualToAnchor:root.centerYAnchor],
    ]];

    [window setFrame:frame display:YES];
    [window orderFrontRegardless];
    return window;
}

static void displayReconfigured(CGDirectDisplayID, CGDisplayChangeSummaryFlags, void *);

static void stopMonitors(void) {
    if (gWatchdog) {
        [gWatchdog invalidate];
        gWatchdog = nil;
    }
    if (gDisplayCallbackRegistered) {
        gDisplayCallbackRegistered = false;
        CGDisplayRemoveReconfigurationCallback(displayReconfigured, NULL);
    }
    if (gEventTap) {
        CGEventTapEnable(gEventTap, false);
        if (gTapRunLoopSource) {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), gTapRunLoopSource, kCFRunLoopCommonModes);
            CFRelease(gTapRunLoopSource);
            gTapRunLoopSource = NULL;
        }
        CFMachPortInvalidate(gEventTap);
        CFRelease(gEventTap);
        gEventTap = NULL;
    }
    for (int i = 0; i < 3; i++) {
        if (gSignals[i]) {
            dispatch_source_cancel(gSignals[i]);
            gSignals[i] = nil;
        }
    }
    for (id observer in gObservers) {
        [NSNotificationCenter.defaultCenter removeObserver:observer];
        [NSWorkspace.sharedWorkspace.notificationCenter removeObserver:observer];
        [NSDistributedNotificationCenter.defaultCenter removeObserver:observer];
    }
    [gObservers removeAllObjects];
}

// Everything here runs on the helper's AppKit thread. Never wait for the
// capture worker, a terminal packet, or lock confirmation on that thread.
static void checkLock(void) {
    if (!privacyCanFinishTeardown(&gLifecycle, observeLock(), CACurrentMediaTime())) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC),
                       dispatch_get_main_queue(), ^{ checkLock(); });
        return;
    }
    const char *result = gLifecycle.outcome == LockVerified ? "confirmed" :
                         gLifecycle.outcome == LockFailed ? "failed" : "unknown";
    os_log(OS_LOG_DEFAULT, "Privacy lock %{public}s (requested=%d)", result, gLifecycle.lockRequested);
    closeAllCurtains();
    exit(gLifecycle.outcome == LockVerified ? 0 : 1);
}

static void beginTeardown(PrivacyEndReason reason) {
    if (!privacyRequestEnd(&gLifecycle, reason, CACurrentMediaTime(), observeLock()))
        return;
    if (gLifecycle.lockRequested) {
        os_log(OS_LOG_DEFAULT, "Privacy lock requested (reason=%d)", reason);
        requestPrivacyLock();
    }
    guardWrite(GuardSocket, reason);
    dispatch_source_cancel(workerChannel);
    stopMonitors();
    checkLock();
}

static void triggerTeardownAsync(PrivacyEndReason reason) {
    dispatch_async(dispatch_get_main_queue(), ^{ beginTeardown(reason); });
}

static bool reconcileDisplays(void) {
    if (gLifecycle.state != PrivacyStateActive)
        return true;
    PrivacyDisplay displays[PRIVACY_MAX_DISPLAYS];
    size_t count = snapshotDisplays(displays, PRIVACY_MAX_DISPLAYS);
    PrivacyCurtainPlan nextPlan;
    PrivacyTopologyStatus status = privacyValidateChange(
        &gActivePlan, displays, count, gRequiredTargetID, gSessionVirtualID, &nextPlan);
    if (status != PrivacyTopologyOk) {
        triggerTeardownAsync(PrivacyEndDisplayChange);
        return false;
    }

    // Close curtains for physical displays that are no longer online/active.
    NSMutableArray<NSNumber *> *stale = [NSMutableArray array];
    for (NSNumber *key in gCurtains) {
        if (!privacyPlanContains(&nextPlan, key.unsignedIntValue))
            [stale addObject:key];
    }
    for (NSNumber *key in stale) {
        NSWindow *w = gCurtains[key];
        [w orderOut:nil];
        [w close];
        [gCurtains removeObjectForKey:key];
    }

    // Keep every covered physical display's curtain aligned and verified.
    for (size_t i = 0; i < nextPlan.count; i++) {
        CGDirectDisplayID id = nextPlan.ids[i];
        NSScreen *screen = screenForDisplay(id);
        NSWindow *w = gCurtains[@(id)];
        if (!screen || !w) {
            triggerTeardownAsync(PrivacyEndDisplayChange);
            return false;
        }
        if (!NSEqualRects(w.frame, screen.frame))
            [w setFrame:screen.frame display:YES];
        if (!w.visible)
            [w orderFrontRegardless];
        if (!w.visible || !privacyCurtainCoversDisplay(w.frame, screen.frame)) {
            triggerTeardownAsync(PrivacyEndDisplayChange);
            return false;
        }
    }
    gActivePlan = nextPlan;
    return true;
}

static void displayReconfigured(CGDirectDisplayID display __unused,
                                CGDisplayChangeSummaryFlags flags, void *userInfo __unused) {
    if (flags & kCGDisplayBeginConfigurationFlag)
        return;
    dispatch_async(dispatch_get_main_queue(), ^{
        reconcileDisplays();
    });
}

static CGEventRef tapCallback(CGEventTapProxy proxy __unused, CGEventType type, CGEventRef event,
                              void *refcon __unused) {
    if (gLifecycle.state != PrivacyStateActive)
        return event;

    PrivacyEventKind kind;
    switch (type) {
    case kCGEventTapDisabledByTimeout:
    case kCGEventTapDisabledByUserInput:
        kind = PrivacyEventTapDisabled;
        break;
    case kCGEventKeyDown:
    case kCGEventKeyUp:
    case kCGEventFlagsChanged:
        kind = PrivacyEventKey;
        break;
    case kCGEventLeftMouseDown:
    case kCGEventLeftMouseUp:
    case kCGEventRightMouseDown:
    case kCGEventRightMouseUp:
    case kCGEventOtherMouseDown:
    case kCGEventOtherMouseUp:
    case kCGEventLeftMouseDragged:
    case kCGEventRightMouseDragged:
    case kCGEventOtherMouseDragged:
        kind = PrivacyEventButton;
        break;
    case kCGEventScrollWheel:
        kind = PrivacyEventScroll;
        break;
    case kCGEventMouseMoved:
        kind = PrivacyEventMove;
        break;
    default:
        return event;
    }

    int64_t userData = event ? CGEventGetIntegerValueField(event, kCGEventSourceUserData) : 0;
    int32_t sourcePid =
        event ? (int32_t)CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) : 0;
    double dx = (kind == PrivacyEventMove && event)
                    ? CGEventGetDoubleValueField(event, kCGMouseEventDeltaX)
                    : 0.0;
    double dy = (kind == PrivacyEventMove && event)
                    ? CGEventGetDoubleValueField(event, kCGMouseEventDeltaY)
                    : 0.0;

    if (privacyClassifyEvent(&gInputTracker, kind, userData, sourcePid, dx, dy,
                             CACurrentMediaTime()) == PrivacyInputTriggerLock) {
        triggerTeardownAsync(PrivacyEndLocalInput);
    }
    return event;
}

static CGEventMask privacyEventMask(void) {
    return CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp) |
           CGEventMaskBit(kCGEventFlagsChanged) | CGEventMaskBit(kCGEventLeftMouseDown) |
           CGEventMaskBit(kCGEventLeftMouseUp) | CGEventMaskBit(kCGEventRightMouseDown) |
           CGEventMaskBit(kCGEventRightMouseUp) | CGEventMaskBit(kCGEventOtherMouseDown) |
           CGEventMaskBit(kCGEventOtherMouseUp) | CGEventMaskBit(kCGEventMouseMoved) |
           CGEventMaskBit(kCGEventLeftMouseDragged) | CGEventMaskBit(kCGEventRightMouseDragged) |
           CGEventMaskBit(kCGEventOtherMouseDragged) | CGEventMaskBit(kCGEventScrollWheel);
}

bool privacyWindowOnVirtual(CGRect windowRect) {
    PrivacyDisplay displays[PRIVACY_MAX_DISPLAYS];
    size_t count = snapshotDisplays(displays, PRIVACY_MAX_DISPLAYS);
    return privacyRectOnVirtual(windowRect, displays, count, gSessionVirtualID);
}

bool privacyPreflight(CGRect *virtualVisibleArea, NSString **error) {
    if (privacySessionLocked()) {
        if (error)
            *error = @"Privacy mode requires an already unlocked Mac session. Unlock the Mac "
                     @"locally first.";
        return false;
    }
    if (!resolveLockFunction()) {
        if (error)
            *error = @"Privacy mode cannot request macOS screen lock on this system.";
        return false;
    }

    // CoreGraphics can silently remove keyboard events from a mixed mask.
    // Probe only key-down so a mouse-only grant cannot pass preflight.
    CFMachPortRef probe = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap,
                                           kCGEventTapOptionListenOnly, CGEventMaskBit(kCGEventKeyDown),
                                           tapCallback, NULL);
    if (!probe) {
        if (error)
            *error = @"Privacy mode requires Accessibility or Input Monitoring permission to "
                     @"detect local input.";
        return false;
    }
    CFMachPortInvalidate(probe);
    CFRelease(probe);

    if (virtualVisibleArea) {
        PrivacyDisplay displays[PRIVACY_MAX_DISPLAYS];
        size_t count = snapshotDisplays(displays, PRIVACY_MAX_DISPLAYS);
        PrivacyCurtainPlan plan;
        PrivacyTopologyStatus status =
            privacyPlanCurtains(displays, count, 0, 0, &plan);
        if (status != PrivacyTopologyOk) {
            if (error)
                *error = topologyErrorMessage(status);
            return false;
        }
        for (size_t i = 0; i < plan.count; i++) {
            NSScreen *s = screenForDisplay(plan.ids[i]);
            if (!s || !privacyRectValid(s.frame)) {
                if (error)
                    *error = topologyErrorMessage(PrivacyTopologyCoverageIncomplete);
                return false;
            }
        }
        *virtualVisibleArea = virtualVisibleRect(plan.primaryVirtualID);
    }
    return true;
}

static bool cover(GuardHello hello, NSString **error) {
    if (!privacyPreflight(NULL, error))
        return false;
    CGDirectDisplayID requiredTargetID = hello.target, sessionVirtualID = hello.temporary;
    PrivacyDisplay displays[PRIVACY_MAX_DISPLAYS];
    size_t count = snapshotDisplays(displays, PRIVACY_MAX_DISPLAYS);
    PrivacyCurtainPlan plan;
    PrivacyTopologyStatus status =
        privacyPlanCurtains(displays, count, requiredTargetID, sessionVirtualID, &plan);
    if (status != PrivacyTopologyOk) {
        if (error)
            *error = topologyErrorMessage(status);
        return false;
    }

    CFMachPortRef tap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap,
                                         kCGEventTapOptionListenOnly, privacyEventMask(),
                                         tapCallback, NULL);
    if (!tap) {
        if (error)
            *error = @"Privacy mode requires Accessibility or Input Monitoring permission to "
                     @"detect local input.";
        return false;
    }
    CFRunLoopSourceRef rlSource = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
    if (!rlSource) {
        CFMachPortInvalidate(tap);
        CFRelease(tap);
        if (error)
            *error = @"Privacy mode could not attach local input monitor.";
        return false;
    }

    gCurtains = [NSMutableDictionary dictionary];
    for (size_t i = 0; i < plan.count; i++) {
        CGDirectDisplayID id = plan.ids[i];
        NSScreen *screen = screenForDisplay(id);
        if (!screen || !privacyRectValid(screen.frame)) {
            closeAllCurtains();
            CFRelease(rlSource);
            CFMachPortInvalidate(tap);
            CFRelease(tap);
            if (error)
                *error = topologyErrorMessage(PrivacyTopologyCoverageIncomplete);
            return false;
        }
        NSWindow *curtain = createCurtainWindow(screen);
        if (!curtain.visible || !privacyCurtainCoversDisplay(curtain.frame, screen.frame)) {
            if (curtain) {
                [curtain orderOut:nil];
                [curtain close];
            }
            closeAllCurtains();
            CFRelease(rlSource);
            CFMachPortInvalidate(tap);
            CFRelease(tap);
            if (error)
                *error = topologyErrorMessage(PrivacyTopologyCoverageIncomplete);
            return false;
        }
        gCurtains[@(id)] = curtain;
    }

    gRequiredTargetID = plan.primaryVirtualID;
    gSessionVirtualID = sessionVirtualID;
    gActivePlan = plan;
    gEventTap = tap;
    gTapRunLoopSource = rlSource;
    gInputTracker = (PrivacyInputTracker){.remoteTag = hello.tag, .hostPid = getppid()};
    gLifecycle = (PrivacyLifecycle){0};
    privacyBegin(&gLifecycle);

    CFRunLoopAddSource(CFRunLoopGetMain(), gTapRunLoopSource, kCFRunLoopCommonModes);
    CGEventTapEnable(gEventTap, true);

    if (CGDisplayRegisterReconfigurationCallback(displayReconfigured, NULL) == kCGErrorSuccess)
        gDisplayCallbackRegistered = true;

    gObservers = [NSMutableArray array];
    [gObservers
        addObject:[NSNotificationCenter.defaultCenter
                      addObserverForName:NSApplicationDidChangeScreenParametersNotification
                                  object:nil
                                   queue:NSOperationQueue.mainQueue
                              usingBlock:^(NSNotification *note __unused) {
                                  reconcileDisplays();
                              }]];
    NSNotificationCenter *ws = NSWorkspace.sharedWorkspace.notificationCenter;
    [gObservers addObject:[ws addObserverForName:NSWorkspaceWillSleepNotification
                                          object:nil
                                           queue:NSOperationQueue.mainQueue
                                      usingBlock:^(NSNotification *note __unused) {
                                          triggerTeardownAsync(PrivacyEndSystemSleep);
                                      }]];
    [gObservers addObject:[ws addObserverForName:NSWorkspaceScreensDidSleepNotification
                                          object:nil
                                           queue:NSOperationQueue.mainQueue
                                      usingBlock:^(NSNotification *note __unused) {
                                          reconcileDisplays();
                                      }]];
    [gObservers
        addObject:[NSDistributedNotificationCenter.defaultCenter
                      addObserverForName:@"com.apple.screenIsLocked"
                                  object:nil
                                   queue:NSOperationQueue.mainQueue
                              usingBlock:^(NSNotification *note __unused) {
                                  if (privacySessionLocked())
                                      beginTeardown(PrivacyEndAlreadyLocked);
                              }]];

    const int sigs[3] = {SIGTERM, SIGINT, SIGHUP};
    for (int i = 0; i < 3; i++) {
        signal(sigs[i], SIG_IGN);
        gSignals[i] =
            dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, sigs[i], 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(gSignals[i], ^{
            beginTeardown(PrivacyEndSignal);
        });
        dispatch_resume(gSignals[i]);
    }

    return true;
}

// This entry is private to the signed worker. Reject standalone invocations
// before creating NSApplication, observing input, or requesting a screen lock.
_Noreturn void frostlightPrivacyHelper(void) {
    @autoreleasepool {
        char worker[PROC_PIDPATHINFO_MAXSIZE], own[PROC_PIDPATHINFO_MAXSIZE];
        struct stat lease;
        GuardHello hello;
        struct pollfd fd = {GuardSocket, POLLIN, 0};
        if (getppid() <= 1 || proc_pidpath(getppid(), worker, sizeof worker) <= 0 ||
            proc_pidpath(getpid(), own, sizeof own) <= 0 || strcmp(worker, own) ||
            fstat(GuardLease, &lease) || !S_ISREG(lease.st_mode) || lease.st_uid != geteuid() ||
            poll(&fd, 1, 3000) != 1 ||
            recv(GuardSocket, &hello, sizeof hello, MSG_DONTWAIT) != sizeof hello || !hello.tag)
            _exit(2);

        [NSApplication sharedApplication];
        NSString *error = nil;
        if (!cover(hello, &error)) {
            const char *message = (error ?: @"Privacy mode unavailable").UTF8String;
            send(GuardSocket, message, strlen(message), MSG_DONTWAIT | MSG_NOSIGNAL);
            exit(1);
        }
        lastWorkerPulse = CACurrentMediaTime();
        workerChannel = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, GuardSocket, 0,
                                               dispatch_get_main_queue());
        dispatch_source_set_event_handler(workerChannel, ^{
            uint8_t bytes[64];
            ssize_t n = recv(GuardSocket, bytes, sizeof bytes, MSG_DONTWAIT);
            if (n < 0 && (errno == EAGAIN || errno == EINTR))
                return;
            if (n <= 0) {
                beginTeardown(PrivacyEndDisconnect);
                return;
            }
            lastWorkerPulse = CACurrentMediaTime();
        });
        dispatch_resume(workerChannel);
        gWatchdog = [NSTimer timerWithTimeInterval:0.25 repeats:YES block:^(NSTimer *timer __unused) {
            if (privacySessionLocked())
                beginTeardown(PrivacyEndAlreadyLocked);
            else if (privacyWorkerLost(CACurrentMediaTime(), lastWorkerPulse))
                beginTeardown(PrivacyEndDisconnect);
            else if (!CGEventTapIsEnabled(gEventTap))
                beginTeardown(PrivacyEndLocalInput);
            else if (reconcileDisplays() && !guardWrite(GuardSocket, GuardPulse))
                beginTeardown(PrivacyEndDisconnect);
        }];
        [NSRunLoop.mainRunLoop addTimer:gWatchdog forMode:NSRunLoopCommonModes];
        [CATransaction flush];
        if (!CGEventTapIsEnabled(gEventTap) || !reconcileDisplays() || privacySessionLocked() ||
            !guardWrite(GuardSocket, GuardReady))
            beginTeardown(PrivacyEndStreamError);
        [NSApp run];
        beginTeardown(PrivacyEndSignal);
        while (true)
            [NSRunLoop.mainRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
    }
}
