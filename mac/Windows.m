#import "Host.h"
#import "WindowGeometry.h"
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <stdatomic.h>
#include <time.h>
#include <unistd.h>

// Correlate Accessibility windows with ScreenCaptureKit IDs. If this private
// lookup is unavailable, keep capture read-only rather than guessing by title.
extern AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *) __attribute__((weak_import));

// Immutable after startWindow(), except main-queue tracking fields below.
typedef struct {
    CGWindowID selected;
    int layer;
    AXUIElementRef app, window;
    CGRect groupDisplay;
    bool resolving, wasFocused;
    CGWindowID modal;
} MirrorState;

// Accessed across the main queue and serial input thread under @synchronized(owner).
typedef struct {
    CGRect bounds;
    uint8_t blockedState;
    bool blockedByHitTest;
    double blockedUntil;
    CGWindowID blockedCandidate;
} SharedState;

static MirrorState mirror;
static SharedState shared;
static NSRunningApplication *owner;
static NSSet<NSNumber *> *secondary;
static NSMutableSet<NSNumber *> *seenOnScreen;
static NSMutableDictionary<NSNumber *, NSNumber *> *appearedAt;
static NSMutableSet<NSNumber *> *spawnedChildren;
static NSMutableSet<NSNumber *> *unshareable;
static atomic_uint_least64_t lastPressNs, lastReleaseNs;

static uint64_t monotonicNs(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static double monotonicSeconds(void) { return (double)monotonicNs() * 1e-9; }

static bool windowInfoForOwner(CGWindowID wid, CGRect *rect, int *layerOut, NSString **titleOut) {
    if (!wid || !owner || owner.terminated)
        return false;
    NSArray *rows =
        CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
    NSDictionary *row = rows.firstObject;
    if (!row || [row[(__bridge id)kCGWindowOwnerPID] intValue] != owner.processIdentifier ||
        [row[(__bridge id)kCGWindowAlpha] doubleValue] <= 0)
        return false;
    NSNumber *onScreen = row[(__bridge id)kCGWindowIsOnscreen];
    if (onScreen && !onScreen.boolValue)
        return false;
    if (!CGRectMakeWithDictionaryRepresentation(
            (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], rect) ||
        CGRectIsEmpty(*rect))
        return false;
    if (layerOut)
        *layerOut = [row[(__bridge id)kCGWindowLayer] intValue];
    if (titleOut)
        *titleOut = row[(__bridge id)kCGWindowName];
    return true;
}

static NSString *cleanField(NSString *value) {
    if (!value.length)
        return @"";
    NSString *s = [[value componentsSeparatedByCharactersInSet:NSCharacterSet.controlCharacterSet]
        componentsJoinedByString:@" "];
    return s.length > 160 ? [s substringToIndex:160] : s;
}

static void spawnChildWindow(CGWindowID wid, BOOL floating, NSString *title) {
    if (!wid || !owner || owner.terminated)
        return;
    NSString *appName = cleanField(owner.localizedName ?: @"");
    if (!appName.length)
        appName = @"Mac";
    NSString *cleanTitle = cleanField(title);
    if (!cleanTitle.length)
        cleanTitle = appName;
    NSString *payload = [NSString
        stringWithFormat:@"%u\t%d\t%@\t%@\t%@", wid, owner.processIdentifier,
                         floating ? @"float" : @"tile", appName, cleanTitle];
    NSData *data = [payload dataUsingEncoding:NSUTF8StringEncoding];
    if (data.length > 0 && data.length <= 1024)
        sendRecord(RECORD_CHILD_WINDOW, data.bytes, data.length);
}

static void publishBlocked(uint8_t state, CGWindowID candidate, bool byHitTest) {
    if (!owner)
        return;
    bool changed = false;
    @synchronized(owner) {
        if (state == 0) {
            candidate = 0;
            byHitTest = false;
            shared.blockedUntil = 0;
        } else if (byHitTest) {
            shared.blockedUntil = monotonicSeconds() + 3.0;
        } else {
            shared.blockedUntil = 0;
        }
        shared.blockedCandidate = candidate;
        shared.blockedByHitTest = byHitTest;
        if (shared.blockedState != state) {
            shared.blockedState = state;
            changed = true;
        }
    }
    if (changed)
        sendRecord(RECORD_BLOCKED, &state, sizeof(state));
}

static void refreshWindowsAsync(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (mirror.selected && owner && !owner.terminated)
            trackWindow();
    });
}

static id attribute(AXUIElementRef element, CFStringRef key) {
    CFTypeRef value = NULL;
    if (!element || AXUIElementCopyAttributeValue(element, key, &value) != kAXErrorSuccess)
        return nil;
    return CFBridgingRelease(value);
}

static CGWindowID identifier(AXUIElementRef element) {
    CGWindowID wid = 0;
    if (!element || !_AXUIElementGetWindow || _AXUIElementGetWindow(element, &wid) != kAXErrorSuccess)
        return 0;
    return wid;
}

static void attachInput(void) {
    mirror.app = AXUIElementCreateApplication(owner.processIdentifier);
    AXUIElementSetMessagingTimeout(mirror.app, 0.2);
    for (id candidate in attribute(mirror.app, kAXWindowsAttribute)) {
        AXUIElementRef element = (__bridge AXUIElementRef)candidate;
        if (identifier(element) == mirror.selected) {
            mirror.window = (AXUIElementRef)CFRetain(element);
            return;
        }
    }
    // Floating panels (e.g. QLPreviewPanel) can be omitted from AXWindows.
    for (id key in @[ (__bridge id)kAXFocusedWindowAttribute,
                      (__bridge id)kAXMainWindowAttribute ]) {
        id candidate = attribute(mirror.app, (__bridge CFStringRef)key);
        AXUIElementRef element = (__bridge AXUIElementRef)candidate;
        if (identifier(element) == mirror.selected) {
            mirror.window = (AXUIElementRef)CFRetain(element);
            return;
        }
    }
}

static bool included(AXUIElementRef element) {
    CGWindowID wid = identifier(element);
    @synchronized(owner) {
        if (wid == mirror.selected || [secondary containsObject:@(wid)])
            return true;
    }
    // An attached sheet has its own AX window ID, even when it is drawn
    // inline by ScreenCaptureKit and has no separate shareable window.
    if ([attribute(element, kAXRoleAttribute) isEqual:@"AXSheet"])
        return identifier((__bridge AXUIElementRef)attribute(element, kAXParentAttribute)) ==
               mirror.selected;
    return false;
}

static bool acceptsKeys(void) {
    return mirror.window && !owner.terminated &&
           included((__bridge AXUIElementRef)attribute(mirror.app, kAXFocusedWindowAttribute));
}

static bool focused(void) { return owner.active && acceptsKeys(); }

bool inputFocused(void) { return frostlightControlsReady() && (!mirror.selected || focused()); }

static bool candidateAdmittable(CGWindowID wid, int *layerOut, NSString **titleOut) {
    CGRect rect;
    int layer = 0;
    if (!wid || wid == mirror.selected || !windowInfoForOwner(wid, &rect, &layer, titleOut))
        return false;
    if (layer != 0 && !companionIsFloatingLayer(layer))
        return false;
    if (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))
        return false;
    if (layerOut)
        *layerOut = layer;
    return true;
}

static void reportFocusBlocked(void) {
    if (!owner || owner.terminated)
        return;
    if (owner.active && mirror.app) {
        AXUIElementRef key =
            (__bridge AXUIElementRef)attribute(mirror.app, kAXFocusedWindowAttribute);
        CGWindowID wid = identifier(key);
        if (candidateAdmittable(wid, NULL, NULL)) {
            publishBlocked(1, wid, false);
            return;
        }
    }
    publishBlocked(2, 0, false);
}

static void reportHitBlocked(AXUIElementRef element) {
    if (!owner || owner.terminated)
        return;
    pid_t pid = 0;
    if (element && AXUIElementGetPid(element, &pid) == kAXErrorSuccess &&
        pid == owner.processIdentifier && pid != getpid()) {
        CGWindowID wid = identifier(element);
        if (!wid)
            wid = identifier((__bridge AXUIElementRef)attribute(element, kAXWindowAttribute));
        if (!wid)
            wid = identifier(
                (__bridge AXUIElementRef)attribute(element, kAXTopLevelUIElementAttribute));
        if (candidateAdmittable(wid, NULL, NULL)) {
            publishBlocked(1, wid, true);
            return;
        }
    }
    publishBlocked(2, 0, true);
}

void focusWindow(void) {
    if (!mirror.window)
        return;
    dispatch_sync(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated ||
            identifier(mirror.window) != mirror.selected)
            return;
        [owner activateWithOptions:0];
        AXUIElementSetAttributeValue(mirror.window, kAXMainAttribute, kCFBooleanTrue);
        AXUIElementSetAttributeValue(mirror.app, kAXFocusedWindowAttribute, mirror.window);
        AXUIElementSetAttributeValue(mirror.window, kAXFocusedAttribute, kCFBooleanTrue);
        AXUIElementPerformAction(mirror.window, kAXRaiseAction);
    });
    // AppKit completes activation asynchronously. Wait on the input queue
    // so a drop followed immediately by paste reaches the intended window.
    for (int i = 0; i < 12 && !focused(); i++)
        [NSThread sleepForTimeInterval:0.01];
    if (focused())
        publishBlocked(0, 0, false);
    else
        reportFocusBlocked();
}

void admitBlockedWindow(void) {
    if (!mirror.window)
        return;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated)
            return;
        CGWindowID wid = 0;
        @synchronized(owner) {
            wid = shared.blockedCandidate;
        }
        int layer = 0;
        NSString *title = nil;
        if (!candidateAdmittable(wid, &layer, &title)) {
            publishBlocked(2, 0, false);
            return;
        }
        [spawnedChildren addObject:@(wid)];
        publishBlocked(0, 0, false);
        spawnChildWindow(wid, companionIsFloatingLayer(layer), title);
    });
}

void closeWindow(void) {
    if (!mirror.window || mirror.layer <= 0)
        return;
    dispatch_sync(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated ||
            identifier(mirror.window) != mirror.selected)
            return;
        id closeBtn = attribute(mirror.window, kAXCloseButtonAttribute);
        if (closeBtn)
            AXUIElementPerformAction((__bridge AXUIElementRef)closeBtn, kAXPressAction);
        else
            AXUIElementPerformAction(mirror.window, CFSTR("AXCancel"));
    });
}

static bool serverFrame(CGRect *rect) {
    NSArray *rows = CFBridgingRelease(
        CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, mirror.selected));
    NSDictionary *row = rows.firstObject;
    if (owner.terminated || [row[(__bridge id)kCGWindowOwnerPID] intValue] != owner.processIdentifier)
        return false;
    if (mirror.layer > 0) {
        NSNumber *onScreen = row[(__bridge id)kCGWindowIsOnscreen];
        if ((onScreen && !onScreen.boolValue) || [row[(__bridge id)kCGWindowAlpha] doubleValue] <= 0)
            return false;
    }
    return CGRectMakeWithDictionaryRepresentation(
        (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], rect);
}

static CGRect windowArea(CGRect current) {
    CGDirectDisplayID displays[32], chosen = 0;
    uint32_t count = 0;
    if (CGGetDisplaysWithRect(current, 32, displays, &count) != kCGErrorSuccess)
        return CGRectZero;
    CGRect area = CGRectZero;
    CGFloat best = 0;
    for (uint32_t i = 0; i < count; i++) {
        CGRect display = CGDisplayBounds(displays[i]);
        CGRect overlap = CGRectIntersection(current, display);
        if (CGRectIsEmpty(overlap))
            continue;
        CGFloat score = overlap.size.width * overlap.size.height;
        if (score > best) {
            best = score;
            chosen = displays[i];
            area = display;
        }
    }
    for (NSScreen *screen in NSScreen.screens)
        if ([screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue] == chosen)
            return windowWorkArea(area, screen.frame, screen.visibleFrame);
    return area;
}

static bool elementFrame(AXUIElementRef element, CGRect *frame) {
    id pos = attribute(element, kAXPositionAttribute);
    id size = attribute(element, kAXSizeAttribute);
    return pos && size &&
           AXValueGetValue((__bridge AXValueRef)pos, kAXValueCGPointType, &frame->origin) &&
           AXValueGetValue((__bridge AXValueRef)size, kAXValueCGSizeType, &frame->size) &&
           !CGRectIsEmpty(*frame);
}

static bool windowFrame(CGRect *frame) { return elementFrame(mirror.window, frame); }

static CGRect popupRect(CGRect server) {
    if (!mirror.window)
        return server;
    AXUIElementRef system = AXUIElementCreateSystemWide();
    AXUIElementSetMessagingTimeout(system, 0.05);
    AXUIElementRef hit = NULL;
    AXError err = AXUIElementCopyElementAtPosition(system, CGRectGetMidX(server),
                                                   CGRectGetMidY(server), &hit);
    CFRelease(system);
    if (err != kAXErrorSuccess || !hit)
        return server;
    CGRect best = CGRectZero;
    AXUIElementRef current = hit;
    for (int depth = 0; current && depth < 8; depth++) {
        pid_t pid = 0;
        if (AXUIElementGetPid(current, &pid) == kAXErrorSuccess &&
            pid == owner.processIdentifier) {
            NSString *role = attribute(current, kAXRoleAttribute);
            CGRect frame;
            if (([role isEqual:@"AXMenu"] || [role isEqual:@"AXPopover"]) &&
                elementFrame(current, &frame) &&
                CGRectContainsRect(CGRectInset(server, -1, -1), frame))
                best = frame;
        }
        id next = attribute(current, kAXParentAttribute);
        CFRelease(current);
        current = next ? (AXUIElementRef)CFRetain((__bridge CFTypeRef)next) : NULL;
    }
    if (current)
        CFRelease(current);
    return popupBounds(server, best);
}

static void setWindowValue(CFStringRef key, AXValueType type, const void *data) {
    if (!frostlightControlsReady())
        return;
    AXValueRef value = AXValueCreate(type, data);
    if (value) {
        AXUIElementSetAttributeValue(mirror.window, key, value);
        CFRelease(value);
    }
}

static void fitMirror(CGSize requested) {
    Boolean resizable = false;
    CGRect current;
    if (identifier(mirror.window) != mirror.selected ||
        [attribute(mirror.window, CFSTR("AXFullScreen")) boolValue] ||
        AXUIElementIsAttributeSettable(mirror.window, kAXSizeAttribute, &resizable) !=
            kAXErrorSuccess ||
        !resizable || !windowFrame(&current))
        return;
    CGRect server;
    if (!serverFrame(&server) || CGRectIsEmpty(server))
        return;
    CGRect area = accessibilityArea(windowArea(server), server, current);
    if (CGRectIsEmpty(area))
        return;
    CGSize wanted = fitWindow(requested, area);
    CGSize size = wanted;
    for (int pass = 0; pass < 2; pass++) {
        // macOS can limit growth to the space below and right of the origin.
        CGPoint origin = windowOrigin(current.origin, size, area);
        if (!CGPointEqualToPoint(origin, current.origin))
            setWindowValue(kAXPositionAttribute, kAXValueCGPointType, &origin);
        if (CGSizeEqualToSize(current.size, size))
            return;
        setWindowValue(kAXSizeAttribute, kAXValueCGSizeType, &size);
        if (!windowFrame(&current))
            return;
        size = constrainedWindow(wanted, current.size, area);
    }
}

bool resizeWindow(int w, int h) {
    if (!mirror.selected)
        return false;
    if (mirror.window)
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!frostlightControlsReady())
                return;
            fitMirror(CGSizeMake(w / 2., h / 2.));
        });
    return true;
}

CGRect inputBounds(CGDirectDisplayID display) {
    if (!mirror.selected)
        return CGDisplayBounds(display);
    @synchronized(owner) {
        return shared.bounds;
    }
}

// Keys go directly to the verified process. Pointer clicks need macOS hit
// testing, so verify the actual topmost AX window before posting a press.
bool deliverInput(CGEventRef event, uint8_t kind, bool down) {
    if (!mirror.selected) {
        CGEventPost(kCGHIDEventTap, event);
        return true;
    }
    if (!mirror.window || owner.terminated)
        return false;
    bool release = (kind == 'K' || kind == 'B') && !down;
    if (!release && kind == 'K') {
        if (!acceptsKeys()) {
            reportFocusBlocked();
            refreshWindowsAsync();
            return false;
        }
    } else if (!release && !focused()) {
        // Only an intentional press may bring the Mac window forward.
        if (kind != 'B' || !down)
            return false;
        focusWindow();
        if (!focused()) {
            refreshWindowsAsync();
            return false;
        }
    }
    if ((kind == 'B' && down) || kind == 'W') {
        CGPoint p = CGEventGetLocation(event);
        AXUIElementRef element = NULL;
        AXUIElementRef system = AXUIElementCreateSystemWide();
        AXUIElementCopyElementAtPosition(system, p.x, p.y, &element);
        CFRelease(system);
        bool hit = included(element) ||
                   included((__bridge AXUIElementRef)attribute(element, kAXWindowAttribute)) ||
                   included((__bridge AXUIElementRef)attribute(element, kAXTopLevelUIElementAttribute));
        pid_t pid = 0;
        if (element && AXUIElementGetPid(element, &pid) == kAXErrorSuccess &&
            pid == owner.processIdentifier) {
            NSString *role = attribute(element, kAXRoleAttribute);
            if ([role isEqual:@"AXMenuItem"] || [role isEqual:@"AXMenu"])
                hit = true;
        }
        if (!hit) {
            reportHitBlocked(element);
            if (element)
                CFRelease(element);
            refreshWindowsAsync();
            return false;
        }
        if (element)
            CFRelease(element);
    }
    if (!release && !frostlightControlsReady())
        return false;
    if (kind == 'K' || kind == 'B')
        atomic_store(down ? &lastPressNs : &lastReleaseNs, monotonicNs());
    if ((!release && (kind == 'K' || kind == 'B')) || kind == 'W')
        publishBlocked(0, 0, false);
    if (kind == 'K')
        CGEventPostToPid(owner.processIdentifier, event);
    else
        CGEventPost(kCGHIDEventTap, event);
    return true;
}

static CGSize pixels(CGSize points) {
    CGFloat scale = MIN(2., MAX_DIMENSION / MAX(points.width, points.height));
    return CGSizeMake(MAX(2, (int)round(points.width * scale) & ~1),
                      MAX(2, (int)round(points.height * scale) & ~1));
}

// Scan on-screen windows of the owning app in front-to-back order, updating
// visibility provenance and returning visible rows strictly above `mirror.selected`.
static NSArray<NSDictionary *> *scanOwnerWindowsAbove(BOOL recordAppeared, double now) {
    NSArray *allRows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    NSMutableSet<NSNumber *> *current = [NSMutableSet set];
    NSMutableArray<NSDictionary *> *above = [NSMutableArray array];
    bool seenSelected = false;
    for (NSDictionary *row in allRows) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        if (!number)
            continue;
        if (number.unsignedIntValue == mirror.selected) {
            seenSelected = true;
            continue;
        }
        if ([row[(__bridge id)kCGWindowOwnerPID] intValue] != owner.processIdentifier)
            continue;
        CGRect rect;
        if (!CGRectMakeWithDictionaryRepresentation(
                (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &rect) ||
            CGRectIsEmpty(rect) || [row[(__bridge id)kCGWindowAlpha] doubleValue] <= 0)
            continue;
        [current addObject:number];
        if (![seenOnScreen containsObject:number]) {
            [seenOnScreen addObject:number];
            if (recordAppeared)
                appearedAt[number] = @(now);
        }
        if (!seenSelected)
            [above addObject:row];
    }
    NSMutableSet<NSNumber *> *gone = [seenOnScreen mutableCopy];
    [gone minusSet:current];
    for (NSNumber *old in gone) {
        [seenOnScreen removeObject:old];
        [appearedAt removeObjectForKey:old];
        [spawnedChildren removeObject:old];
        [unshareable removeObject:old];
    }
    return above;
}

// Resolve inline attached UI (sheets, dialogs, popups) while spawning separate
// viewer windows for floating panels (layer 3..100) and remote-triggered child
// windows (layer 0) via the pure `classifyCompanion` policy.
static NSDictionary<NSNumber *, NSValue *> *companions(CGRect parent) {
    if (!mirror.window || owner.terminated) {
        mirror.wasFocused = false;
        mirror.modal = 0;
        return @{};
    }
    double now = monotonicSeconds();
    NSArray<NSDictionary *> *above = scanOwnerWindowsAbove(owner.active, now);
    if (!owner.active) {
        mirror.wasFocused = false;
        mirror.modal = 0;
        return @{};
    }
    bool priv = frostlightPrivacyReady();
    AXUIElementRef key = (__bridge AXUIElementRef)attribute(mirror.app, kAXFocusedWindowAttribute);
    CGWindowID focusedWid = identifier(key);
    bool keyPrivacyOk = true;
    if (priv && focusedWid && focusedWid != mirror.selected) {
        for (NSDictionary *row in above) {
            if ([row[(__bridge id)kCGWindowNumber] unsignedIntValue] == focusedWid) {
                CGRect keyRect = CGRectZero;
                CGRectMakeWithDictionaryRepresentation(
                    (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &keyRect);
                keyPrivacyOk = privacyWindowOnVirtual(keyRect);
                break;
            }
        }
    }
    if (focusedWid == mirror.selected) {
        mirror.modal = 0;
    } else if (focusedWid && keyPrivacyOk && mirror.wasFocused &&
               ([attribute(key, kAXModalAttribute) boolValue] ||
                [attribute(key, kAXRoleAttribute) isEqual:@"AXSheet"] ||
                [attribute(key, kAXSubroleAttribute) isEqual:@"AXDialog"])) {
        mirror.modal = focusedWid;
    }

    double lastPress = (double)atomic_load(&lastPressNs) * 1e-9;
    double lastRelease = (double)atomic_load(&lastReleaseNs) * 1e-9;
    NSMutableDictionary *result = [NSMutableDictionary dictionary];
    for (NSDictionary *row in above) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        CGRect rect;
        if (!CGRectMakeWithDictionaryRepresentation(
                (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &rect) ||
            CGRectIsEmpty(rect))
            continue;
        int layer = [row[(__bridge id)kCGWindowLayer] intValue];
        CGRect chosen = companionIsPopupLayer(layer) ? popupRect(rect) : rect;
        CompanionCandidate candidate = {
            .wid = number.unsignedIntValue,
            .layer = layer,
            .rect = chosen,
            .privacyOk = !priv || privacyWindowOnVirtual(chosen),
            .alreadySpawned = [spawnedChildren containsObject:number],
            .unshareable = [unshareable containsObject:number],
            .appearedAt = [appearedAt[number] doubleValue],
        };
        switch (classifyCompanion(candidate, parent, mirror.selected, mirror.layer, focusedWid,
                                  mirror.modal, mirror.wasFocused, lastPress, lastRelease, now)) {
        case CompanionIgnore:
            break;
        case CompanionComposite:
            result[number] = [NSValue valueWithRect:chosen];
            break;
        case CompanionSpawnFloat:
            [spawnedChildren addObject:number];
            spawnChildWindow(candidate.wid, YES, row[(__bridge id)kCGWindowName]);
            break;
        case CompanionSpawnTile:
            [spawnedChildren addObject:number];
            spawnChildWindow(candidate.wid, NO, row[(__bridge id)kCGWindowName]);
            break;
        }
    }
    mirror.wasFocused = (focusedWid == mirror.selected) ||
                        (mirror.modal != 0 && focusedWid == mirror.modal);
    return mirror.wasFocused ? result : @{};
}

static void setGeometry(CGRect rect, SCContentFilter *filter) {
    if (filter || !CGRectEqualToRect(rect, shared.bounds))
        frostlightGeometryChanged();
    CGSize prior = shared.bounds.size;
    @synchronized(owner) {
        shared.bounds = rect;
    }
    CGRect crop = CGRectIsEmpty(mirror.groupDisplay)
                      ? CGRectZero
                      : CGRectOffset(rect, -mirror.groupDisplay.origin.x,
                                     -mirror.groupDisplay.origin.y);
    updateGroup(filter, crop);
    if (!CGSizeEqualToSize(prior, rect.size)) {
        CGSize size = pixels(rect.size);
        resizeCapture(size.width, size.height);
    }
}

static void trackGroup(CGRect parent) {
    NSDictionary *extras = companions(parent);
    NSSet *ids = [NSSet setWithArray:extras.allKeys];
    if (mirror.resolving)
        return;
    if ([ids isEqualToSet:secondary]) {
        CGRect rect = parent;
        for (NSValue *value in extras.allValues)
            rect = CGRectUnion(rect, value.rectValue);
        if (!CGRectIsEmpty(mirror.groupDisplay))
            rect = groupCaptureRect(rect, mirror.groupDisplay);
        if (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))
            return;
        setGeometry(rect, nil);
        return;
    }
    mirror.resolving = true;
    [SCShareableContent
        getShareableContentExcludingDesktopWindows:YES
                               onScreenWindowsOnly:YES
                                 completionHandler:^(SCShareableContent *content, NSError *error) {
                                     dispatch_async(dispatch_get_main_queue(), ^{
                                         mirror.resolving = false;
                                         if (error || owner.terminated)
                                             return;
                                         SCWindow *base = nil;
                                         NSMutableArray *windows = [NSMutableArray array];
                                         NSMutableSet<NSNumber *> *foundIds = [NSMutableSet set];
                                         for (SCWindow *w in content.windows) {
                                             if (w.owningApplication.processID !=
                                                 owner.processIdentifier)
                                                 continue;
                                             if (w.windowID == mirror.selected)
                                                 base = w;
                                             else if ([ids containsObject:@(w.windowID)]) {
                                                 [windows addObject:w];
                                                 [foundIds addObject:@(w.windowID)];
                                             }
                                         }
                                         if (!base)
                                             return;
                                         if (foundIds.count != ids.count) {
                                             NSMutableSet *missing = [ids mutableCopy];
                                             [missing minusSet:foundIds];
                                             [unshareable unionSet:missing];
                                             if ([foundIds isEqualToSet:secondary])
                                                 return;
                                         }
                                         CGRect rect = base.frame;
                                         SCContentFilter *filter = nil;
                                         if (!foundIds.count) {
                                             mirror.groupDisplay = CGRectZero;
                                             filter = [[SCContentFilter alloc]
                                                 initWithDesktopIndependentWindow:base];
                                         } else {
                                             for (SCWindow *w in windows) {
                                                 NSValue *tight = extras[@(w.windowID)];
                                                 rect = CGRectUnion(
                                                     rect, tight ? tight.rectValue : w.frame);
                                             }
                                             [windows addObject:base];
                                             SCDisplay *bestDisplay = nil;
                                             CGFloat bestOverlap = 0;
                                             for (SCDisplay *display in content.displays) {
                                                 if (CGRectContainsRect(display.frame, rect)) {
                                                     bestDisplay = display;
                                                     break;
                                                 }
                                                 CGRect overlap =
                                                     CGRectIntersection(display.frame, base.frame);
                                                 CGFloat area = CGRectIsEmpty(overlap)
                                                                    ? 0
                                                                    : overlap.size.width *
                                                                          overlap.size.height;
                                                 if (area > bestOverlap) {
                                                     bestOverlap = area;
                                                     bestDisplay = display;
                                                 }
                                             }
                                             if (bestDisplay) {
                                                 mirror.groupDisplay = bestDisplay.frame;
                                                 rect = groupCaptureRect(rect, mirror.groupDisplay);
                                                 if (frostlightPrivacyReady() &&
                                                     !privacyWindowOnVirtual(rect))
                                                     return;
                                                 filter = [[SCContentFilter alloc]
                                                      initWithDisplay:bestDisplay
                                                     includingWindows:windows];
                                                 filter.includeMenuBar = NO;
                                             }
                                         }
                                         if (!filter)
                                             return;
                                         @synchronized(owner) {
                                             secondary = [foundIds copy];
                                         }
                                         setGeometry(rect, filter);
                                     });
                                 }];
}

void trackWindow(void) {
    CGRect rect;
    if (!serverFrame(&rect)) {
        privacyStop();
        sendRecord(RECORD_END, NULL, 0);
        frostlightWindowClosedExit();
    }
    if (CGRectIsEmpty(rect))
        return;
    if (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))
        fail(@"Privacy session ended because the window left the virtual display.");
    trackGroup(rect);
    SharedState snap;
    bool candJoined = false;
    @synchronized(owner) {
        snap = shared;
        candJoined = snap.blockedState == 1 && snap.blockedCandidate != 0 &&
                     [secondary containsObject:@(snap.blockedCandidate)];
    }
    if (snap.blockedState != 0 &&
        (candJoined || (!snap.blockedByHitTest && focused()) ||
         (snap.blockedByHitTest && monotonicSeconds() >= snap.blockedUntil))) {
        publishBlocked(0, 0, false);
    }
}

static bool moveWindowToArea(CGRect area) {
    CGRect current;
    if (!frostlightPrivacyReady() || !mirror.window || CGRectIsEmpty(area) ||
        identifier(mirror.window) != mirror.selected ||
        [attribute(mirror.window, CFSTR("AXFullScreen")) boolValue] || !windowFrame(&current))
        return false;
    CGSize size = fitWindow(current.size, area);
    CGPoint origin = windowOrigin(area.origin, size, area);
    setWindowValue(kAXPositionAttribute, kAXValueCGPointType, &origin);
    Boolean resizable = false;
    if (!CGSizeEqualToSize(current.size, size) &&
        AXUIElementIsAttributeSettable(mirror.window, kAXSizeAttribute, &resizable) ==
            kAXErrorSuccess &&
        resizable) {
        setWindowValue(kAXSizeAttribute, kAXValueCGSizeType, &size);
    }
    for (int i = 0; i < 15; i++) {
        if (windowFrame(&current) && privacyWindowOnVirtual(current)) {
            shared.bounds = current;
            return true;
        }
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
    }
    return false;
}

void startWindow(SCWindow *target, int rate, bool allowed, bool privateMode) {
    mirror = (MirrorState){.selected = target.windowID, .layer = (int)target.windowLayer};
    shared = (SharedState){.bounds = target.frame};
    owner = [NSRunningApplication
        runningApplicationWithProcessIdentifier:target.owningApplication.processID];
    if (!owner)
        fail(@"Application closed");
    secondary = [NSSet set];
    seenOnScreen = [NSMutableSet set];
    appearedAt = [NSMutableDictionary dictionary];
    spawnedChildren = [NSMutableSet set];
    unshareable = [NSMutableSet set];
    scanOwnerWindowsAbove(NO, monotonicSeconds());
    if (allowed)
        attachInput();
    if (privateMode) {
        CGRect virtualArea = CGRectZero;
        NSString *error = nil;
        if (!privacyPreflight(&virtualArea, &error))
            fail(error ?: @"Privacy mode unavailable");
        protectWindowSession();
        if (!privacyWindowOnVirtual(shared.bounds) && !moveWindowToArea(virtualArea)) {
            fail(@"Target window is on a physical display and could not be moved to the "
                 @"frostlight virtual display. Move it to frostlight Desktop or use desktop "
                 @"--virtual --private.");
        }
        if (!frostlightPrivacyReady())
            fail(@"Privacy session ended during window placement.");
    } else if (mirror.window) {
        requireOrdinaryLease();
    }
    CGSize size = pixels(shared.bounds.size);
    bool control = mirror.window != NULL;
    sendGreeting(size.width, size.height, control, shared.bounds.size);
    startWindowVideo(target, size.width, size.height, rate, !control);
    if (control)
        watchCursor(NO, UINT32_MAX);
    [NSTimer scheduledTimerWithTimeInterval:0.1
                                    repeats:YES
                                      block:^(NSTimer *timer __unused) {
                                          // Pongs and audio can continue indefinitely after a lock
                                          // has stopped ScreenCaptureKit from delivering pictures.
                                          if (!privateMode && privacySessionLocked()) {
                                              [timer invalidate];
                                              frostlightReconnect();
                                              return;
                                          }
                                          trackWindow();
                                      }];
    startReader(0, control);
}
