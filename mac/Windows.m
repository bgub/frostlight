#import "Host.h"
#import "WindowGeometry.h"
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <stdatomic.h>
#include <time.h>
#include <unistd.h>

// Correlate Accessibility windows with ScreenCaptureKit IDs. If this private
// lookup is unavailable, keep capture read-only rather than guessing by title.
extern AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *) __attribute__((weak_import));

static CGWindowID selected;
static int selectedLayer;
static NSRunningApplication *owner;
static AXUIElementRef app, window;
static CGRect bounds;
static NSSet<NSNumber *> *secondary;
static CGRect groupDisplay;
static bool resolving, wasFocused;
static CGWindowID modal;
static NSMutableSet<NSNumber *> *seenOnScreen;
static NSMutableDictionary<NSNumber *, NSNumber *> *appearedAt;
static NSMutableSet<NSNumber *> *spawnedChildren;
static NSMutableSet<NSNumber *> *unshareable;
static atomic_uint_least64_t lastPressNs, lastReleaseNs;
static uint8_t blockedState;
static bool blockedByHitTest;
static double blockedUntil;
static CGWindowID blockedCandidate;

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
    if (s.length > 160)
        s = [s substringToIndex:160];
    return s;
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
        stringWithFormat:@"win2%u\t%d\t%@\t%@\t%@", wid, owner.processIdentifier,
                         floating ? @"float" : @"tile", appName, cleanTitle];
    NSData *data = [payload dataUsingEncoding:NSUTF8StringEncoding];
    if (data.length > 4 && data.length <= 1024)
        sendPacket(data);
}

static void publishBlocked(uint8_t state, CGWindowID candidate, bool byHitTest) {
    if (!owner)
        return;
    bool changed = false;
    @synchronized(owner) {
        if (state == 0) {
            candidate = 0;
            byHitTest = false;
            blockedUntil = 0;
        } else if (byHitTest) {
            blockedUntil = monotonicSeconds() + 3.0;
        } else {
            blockedUntil = 0;
        }
        blockedCandidate = candidate;
        blockedByHitTest = byHitTest;
        if (blockedState != state) {
            blockedState = state;
            changed = true;
        }
    }
    if (changed) {
        uint8_t packet[5] = {'b', 'l', 'k', '2', state};
        sendPacket([NSData dataWithBytes:packet length:sizeof(packet)]);
    }
}

static void refreshWindowsAsync(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (selected && owner && !owner.terminated)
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
    app = AXUIElementCreateApplication(owner.processIdentifier);
    AXUIElementSetMessagingTimeout(app, 0.2);
    for (id candidate in attribute(app, kAXWindowsAttribute)) {
        AXUIElementRef element = (__bridge AXUIElementRef)candidate;
        if (identifier(element) == selected) {
            window = (AXUIElementRef)CFRetain(element);
            return;
        }
    }
    // Floating panels (e.g. QLPreviewPanel) can be omitted from AXWindows.
    for (id key in @[ (__bridge id)kAXFocusedWindowAttribute,
                      (__bridge id)kAXMainWindowAttribute ]) {
        id candidate = attribute(app, (__bridge CFStringRef)key);
        AXUIElementRef element = (__bridge AXUIElementRef)candidate;
        if (identifier(element) == selected) {
            window = (AXUIElementRef)CFRetain(element);
            return;
        }
    }
}

static bool included(AXUIElementRef element) {
    CGWindowID wid = identifier(element);
    @synchronized(owner) {
        if (wid == selected || [secondary containsObject:@(wid)])
            return true;
    }
    // An attached sheet has its own AX window ID, even when it is drawn
    // inline by ScreenCaptureKit and has no separate shareable window.
    if ([attribute(element, kAXRoleAttribute) isEqual:@"AXSheet"])
        return identifier((__bridge AXUIElementRef)attribute(element, kAXParentAttribute)) == selected;
    return false;
}

static bool acceptsKeys(void) {
    return window && !owner.terminated &&
           included((__bridge AXUIElementRef)attribute(app, kAXFocusedWindowAttribute));
}

static bool focused(void) { return owner.active && acceptsKeys(); }

bool inputFocused(void) { return frostlightControlsReady() && (!selected || focused()); }

static bool candidateAdmittable(CGWindowID wid) {
    CGRect rect;
    int layer = 0;
    if (!wid || wid == selected || !windowInfoForOwner(wid, &rect, &layer, NULL))
        return false;
    if (layer != 0 && !companionIsFloatingLayer(layer))
        return false;
    return !frostlightPrivacyReady() || privacyWindowOnVirtual(rect);
}

static void reportFocusBlocked(void) {
    if (!owner || owner.terminated)
        return;
    if (owner.active && app) {
        AXUIElementRef key = (__bridge AXUIElementRef)attribute(app, kAXFocusedWindowAttribute);
        CGWindowID wid = identifier(key);
        if (candidateAdmittable(wid)) {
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
        if (candidateAdmittable(wid)) {
            publishBlocked(1, wid, true);
            return;
        }
    }
    publishBlocked(2, 0, true);
}

void focusWindow(void) {
    if (!window)
        return;
    dispatch_sync(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated || identifier(window) != selected)
            return;
        [owner activateWithOptions:0];
        AXUIElementSetAttributeValue(window, kAXMainAttribute, kCFBooleanTrue);
        AXUIElementSetAttributeValue(app, kAXFocusedWindowAttribute, window);
        AXUIElementSetAttributeValue(window, kAXFocusedAttribute, kCFBooleanTrue);
        AXUIElementPerformAction(window, kAXRaiseAction);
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
    if (!window)
        return;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated)
            return;
        CGWindowID wid = 0;
        @synchronized(owner) {
            wid = blockedCandidate;
        }
        CGRect rect;
        int layer = 0;
        NSString *title = nil;
        if (!wid || wid == selected || !windowInfoForOwner(wid, &rect, &layer, &title) ||
            (layer != 0 && !companionIsFloatingLayer(layer)) ||
            (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))) {
            publishBlocked(2, 0, false);
            return;
        }
        [spawnedChildren addObject:@(wid)];
        publishBlocked(0, 0, false);
        spawnChildWindow(wid, companionIsFloatingLayer(layer), title);
    });
}

void closeWindow(void) {
    if (!window || selectedLayer <= 0)
        return;
    dispatch_sync(dispatch_get_main_queue(), ^{
        if (!frostlightControlsReady() || owner.terminated || identifier(window) != selected)
            return;
        id closeBtn = attribute(window, kAXCloseButtonAttribute);
        if (closeBtn)
            AXUIElementPerformAction((__bridge AXUIElementRef)closeBtn, kAXPressAction);
        else
            AXUIElementPerformAction(window, CFSTR("AXCancel"));
    });
}

static bool serverFrame(CGRect *rect) {
    NSArray *rows =
        CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, selected));
    NSDictionary *row = rows.firstObject;
    if (owner.terminated || [row[(__bridge id)kCGWindowOwnerPID] intValue] != owner.processIdentifier)
        return false;
    if (selectedLayer > 0) {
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

static bool windowFrame(CGRect *frame) { return elementFrame(window, frame); }

static CGRect popupRect(CGRect server) {
    if (!window)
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
        AXUIElementSetAttributeValue(window, key, value);
        CFRelease(value);
    }
}

static void fitMirror(CGSize requested) {
    Boolean resizable = false;
    CGRect current;
    if (identifier(window) != selected || [attribute(window, CFSTR("AXFullScreen")) boolValue] ||
        AXUIElementIsAttributeSettable(window, kAXSizeAttribute, &resizable) != kAXErrorSuccess ||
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
    if (!selected)
        return false;
    if (window)
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!frostlightControlsReady())
                return;
            fitMirror(CGSizeMake(w / 2., h / 2.));
        });
    return true;
}

CGRect inputBounds(CGDirectDisplayID display) {
    if (!selected)
        return CGDisplayBounds(display);
    @synchronized(owner) {
        return bounds;
    }
}

// Keys go directly to the verified process. Pointer clicks need macOS hit
// testing, so verify the actual topmost AX window before posting a press.
bool deliverInput(CGEventRef event, uint8_t kind, bool down) {
    if (!selected) {
        CGEventPost(kCGHIDEventTap, event);
        return true;
    }
    if (!window || owner.terminated)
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
// visibility provenance and returning visible rows strictly above `selected`.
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
        if (number.unsignedIntValue == selected) {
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
// Omarchy windows for floating panels (layer 3..100) and remote-triggered child
// windows (layer 0) so they render cleanly without union-rect black borders.
static NSDictionary<NSNumber *, NSValue *> *companions(CGRect parent) {
    if (!window || owner.terminated) {
        wasFocused = false;
        modal = 0;
        return @{};
    }
    double now = monotonicSeconds();
    NSArray<NSDictionary *> *above = scanOwnerWindowsAbove(owner.active, now);
    if (!owner.active) {
        wasFocused = false;
        modal = 0;
        return @{};
    }
    bool priv = frostlightPrivacyReady();
    AXUIElementRef key = (__bridge AXUIElementRef)attribute(app, kAXFocusedWindowAttribute);
    CGWindowID wid = identifier(key);
    bool hasKeyRow = false;
    int keyLayer = 0;
    CGRect keyRect = CGRectZero;
    NSString *keyTitle = nil;
    if (wid && wid != selected) {
        for (NSDictionary *row in above) {
            if ([row[(__bridge id)kCGWindowNumber] unsignedIntValue] == wid) {
                hasKeyRow = true;
                keyLayer = [row[(__bridge id)kCGWindowLayer] intValue];
                keyTitle = row[(__bridge id)kCGWindowName];
                CGRectMakeWithDictionaryRepresentation(
                    (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &keyRect);
                break;
            }
        }
    }
    if (wid == selected) {
        modal = 0;
    } else if (wid) {
        bool keyPrivacyOk = !priv || !hasKeyRow || privacyWindowOnVirtual(keyRect);
        if (keyPrivacyOk && wasFocused &&
            ([attribute(key, kAXModalAttribute) boolValue] ||
             [attribute(key, kAXRoleAttribute) isEqual:@"AXSheet"] ||
             [attribute(key, kAXSubroleAttribute) isEqual:@"AXDialog"])) {
            modal = wid;
        }
    }
    // Spawn standalone floating/child Omarchy windows when mirroring a normal
    // layer-0 window, rather than union-compositing them with black cutouts.
    if (selectedLayer == 0) {
        for (NSDictionary *row in above) {
            NSNumber *number = row[(__bridge id)kCGWindowNumber];
            CGWindowID rowId = number.unsignedIntValue;
            if (rowId == modal || [spawnedChildren containsObject:number])
                continue;
            int layer = [row[(__bridge id)kCGWindowLayer] intValue];
            CGRect rect;
            if (!companionIsFloatingLayer(layer) ||
                !CGRectMakeWithDictionaryRepresentation(
                    (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &rect) ||
                CGRectIsEmpty(rect) || !CGRectIntersectsRect(parent, rect))
                continue;
            if (wid != selected && wid != rowId)
                continue;
            if (priv && !privacyWindowOnVirtual(rect))
                continue;
            [spawnedChildren addObject:number];
            spawnChildWindow(rowId, YES, row[(__bridge id)kCGWindowName]);
        }
        if (hasKeyRow && wid != modal && keyLayer == 0 &&
            ![spawnedChildren containsObject:@(wid)] &&
            (!priv || privacyWindowOnVirtual(keyRect))) {
            double appeared = [appearedAt[@(wid)] doubleValue];
            double lastPress = (double)atomic_load(&lastPressNs) * 1e-9;
            double lastRelease = (double)atomic_load(&lastReleaseNs) * 1e-9;
            if (companionIsProvenanceTransient(wasFocused, CGRectIntersectsRect(parent, keyRect),
                                               appeared, lastPress, lastRelease, now)) {
                [spawnedChildren addObject:@(wid)];
                spawnChildWindow(wid, NO, keyTitle);
            }
        }
    }
    bool groupFocused = (wid == selected) || (modal && modal == wid);
    wasFocused = groupFocused;
    if (!groupFocused)
        return @{};
    NSMutableDictionary *result = [NSMutableDictionary dictionary];
    for (NSDictionary *row in above) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        if ([unshareable containsObject:number])
            continue;
        int layer = [row[(__bridge id)kCGWindowLayer] intValue];
        CGRect rect;
        if (!CGRectMakeWithDictionaryRepresentation(
                (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], &rect) ||
            CGRectIsEmpty(rect))
            continue;
        CGRect chosen = CGRectZero;
        if (number.unsignedIntValue == modal) {
            chosen = rect;
        } else if (companionIsPopupLayer(layer) && CGRectIntersectsRect(parent, rect)) {
            chosen = popupRect(rect);
        } else {
            continue;
        }
        if (priv && !privacyWindowOnVirtual(chosen))
            continue;
        result[number] = [NSValue valueWithRect:chosen];
    }
    return result;
}

static void setGeometry(CGRect rect, SCContentFilter *filter) {
    if (filter || !CGRectEqualToRect(rect, bounds))
        frostlightGeometryChanged();
    CGSize prior = bounds.size;
    @synchronized(owner) {
        bounds = rect;
    }
    CGRect crop = CGRectIsEmpty(groupDisplay)
                      ? CGRectZero
                      : CGRectOffset(rect, -groupDisplay.origin.x, -groupDisplay.origin.y);
    updateGroup(filter, crop);
    if (!CGSizeEqualToSize(prior, rect.size)) {
        CGSize size = pixels(rect.size);
        resizeCapture(size.width, size.height);
    }
}

static void trackGroup(CGRect parent) {
    NSDictionary *extras = companions(parent);
    NSSet *ids = [NSSet setWithArray:extras.allKeys];
    if (resolving)
        return;
    if ([ids isEqualToSet:secondary]) {
        CGRect rect = parent;
        for (NSValue *value in extras.allValues)
            rect = CGRectUnion(rect, value.rectValue);
        if (!CGRectIsEmpty(groupDisplay))
            rect = groupCaptureRect(rect, groupDisplay);
        if (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))
            return;
        setGeometry(rect, nil);
        return;
    }
    resolving = true;
    [SCShareableContent
        getShareableContentExcludingDesktopWindows:YES
                               onScreenWindowsOnly:YES
                                 completionHandler:^(SCShareableContent *content, NSError *error) {
                                     dispatch_async(dispatch_get_main_queue(), ^{
                                         resolving = false;
                                         if (error || owner.terminated)
                                             return;
                                         SCWindow *base = nil;
                                         NSMutableArray *windows = [NSMutableArray array];
                                         NSMutableSet<NSNumber *> *foundIds = [NSMutableSet set];
                                         for (SCWindow *w in content.windows) {
                                             if (w.owningApplication.processID !=
                                                 owner.processIdentifier)
                                                 continue;
                                             if (w.windowID == selected)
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
                                             groupDisplay = CGRectZero;
                                             filter = [[SCContentFilter alloc]
                                                 initWithDesktopIndependentWindow:base];
                                         } else {
                                             for (SCWindow *w in windows) {
                                                 NSValue *tight = extras[@(w.windowID)];
                                                 rect = CGRectUnion(rect, tight ? tight.rectValue : w.frame);
                                             }
                                             [windows addObject:base];
                                             SCDisplay *bestDisplay = nil;
                                             CGFloat bestOverlap = 0;
                                             for (SCDisplay *display in content.displays) {
                                                 if (CGRectContainsRect(display.frame, rect)) {
                                                     bestDisplay = display;
                                                     break;
                                                 }
                                                 CGRect overlap = CGRectIntersection(display.frame, base.frame);
                                                 CGFloat area = CGRectIsEmpty(overlap)
                                                                    ? 0
                                                                    : overlap.size.width * overlap.size.height;
                                                 if (area > bestOverlap) {
                                                     bestOverlap = area;
                                                     bestDisplay = display;
                                                 }
                                             }
                                             if (bestDisplay) {
                                                 groupDisplay = bestDisplay.frame;
                                                 rect = groupCaptureRect(rect, groupDisplay);
                                                 if (frostlightPrivacyReady() &&
                                                     !privacyWindowOnVirtual(rect))
                                                     return;
                                                 filter =
                                                     [[SCContentFilter alloc] initWithDisplay:bestDisplay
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
        sendPacket([NSData dataWithBytes:"END1" length:4]);
        frostlightWindowClosedExit();
    }
    if (CGRectIsEmpty(rect))
        return;
    if (frostlightPrivacyReady() && !privacyWindowOnVirtual(rect))
        fail(@"Privacy session ended because the window left the virtual display.");
    trackGroup(rect);
    uint8_t state = 0;
    bool byHit = false;
    double until = 0;
    bool candJoined = false;
    @synchronized(owner) {
        state = blockedState;
        byHit = blockedByHitTest;
        until = blockedUntil;
        candJoined = state == 1 && blockedCandidate != 0 &&
                     [secondary containsObject:@(blockedCandidate)];
    }
    if (state != 0) {
        if (candJoined || (!byHit && focused()) || (byHit && monotonicSeconds() >= until))
            publishBlocked(0, 0, false);
    }
}

static bool moveWindowToArea(CGRect area) {
    CGRect current;
    if (!frostlightPrivacyReady() || !window || CGRectIsEmpty(area) || identifier(window) != selected ||
        [attribute(window, CFSTR("AXFullScreen")) boolValue] || !windowFrame(&current))
        return false;
    CGSize size = fitWindow(current.size, area);
    CGPoint origin = windowOrigin(area.origin, size, area);
    setWindowValue(kAXPositionAttribute, kAXValueCGPointType, &origin);
    Boolean resizable = false;
    if (!CGSizeEqualToSize(current.size, size) &&
        AXUIElementIsAttributeSettable(window, kAXSizeAttribute, &resizable) == kAXErrorSuccess &&
        resizable) {
        setWindowValue(kAXSizeAttribute, kAXValueCGSizeType, &size);
    }
    for (int i = 0; i < 15; i++) {
        if (windowFrame(&current) && privacyWindowOnVirtual(current)) {
            bounds = current;
            return true;
        }
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
    }
    return false;
}

void startWindow(SCWindow *target, int rate, bool allowed, bool privateMode) {
    selected = target.windowID;
    selectedLayer = (int)target.windowLayer;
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
    bounds = target.frame;
    if (allowed)
        attachInput();
    if (privateMode) {
        CGRect virtualArea = CGRectZero;
        NSString *error = nil;
        if (!privacyPreflight(&virtualArea, &error))
            fail(error ?: @"Privacy mode unavailable");
        protectWindowSession();
        if (!privacyWindowOnVirtual(bounds) && !moveWindowToArea(virtualArea)) {
            fail(@"Target window is on a physical display and could not be moved to the "
                 @"frostlight virtual display. Move it to frostlight Desktop or use desktop "
                 @"--virtual --private.");
        }
        if (!frostlightPrivacyReady())
            fail(@"Privacy session ended during window placement.");
    } else if (window) {
        requireOrdinaryLease();
    }
    CGSize size = pixels(bounds.size);
    bool control = window != NULL;
    sendGreeting(size.width, size.height, control, bounds.size);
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
