#import "Host.h"
#import "WindowGeometry.h"
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <dlfcn.h>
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
// Main queue only, kept for the whole session.
static NSMutableSet<NSNumber *> *preexisting, *spawnedChildren, *rejected;
static NSArray<NSDictionary *> *ownerRows;
static NSMutableSet<NSNumber *> *unshareable;

static uint64_t monotonicNs(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static double monotonicSeconds(void) { return (double)monotonicNs() * 1e-9; }

static bool rowBounds(NSDictionary *row, CGRect *rect) {
    return CGRectMakeWithDictionaryRepresentation(
               (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], rect) &&
           !CGRectIsEmpty(*rect);
}

static bool windowInfo(CGWindowID wid, bool requireVisible, bool requireNonEmpty, CGRect *rect,
                       int *layerOut, NSString **titleOut) {
    if (!wid || !owner || owner.terminated)
        return false;
    NSArray *rows =
        CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
    NSDictionary *row = rows.firstObject;
    if (!row || [row[(__bridge id)kCGWindowOwnerPID] intValue] != owner.processIdentifier)
        return false;
    if (requireVisible) {
        NSNumber *onScreen = row[(__bridge id)kCGWindowIsOnscreen];
        if ((onScreen && !onScreen.boolValue) ||
            [row[(__bridge id)kCGWindowAlpha] doubleValue] <= 0)
            return false;
    }
    if (!CGRectMakeWithDictionaryRepresentation(
            (__bridge CFDictionaryRef)row[(__bridge id)kCGWindowBounds], rect) ||
        (requireNonEmpty && CGRectIsEmpty(*rect)))
        return false;
    if (layerOut)
        *layerOut = [row[(__bridge id)kCGWindowLayer] intValue];
    if (titleOut)
        *titleOut = row[(__bridge id)kCGWindowName];
    return true;
}

static NSString *cleanField(NSString *value) {
    NSString *s = cleanTextField(value);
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
        frostlightRecord(RECORD_CHILD_WINDOW, data.bytes, data.length);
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
        frostlightRecord(RECORD_BLOCKED, &state, sizeof(state));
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

bool inputFocused(void) { return !mirror.selected || focused(); }

static AXUIElementRef elementAtPoint(CGPoint point, float timeout) {
    AXUIElementRef system = AXUIElementCreateSystemWide();
    if (timeout > 0)
        AXUIElementSetMessagingTimeout(system, timeout);
    AXUIElementRef hit = NULL;
    AXError err = AXUIElementCopyElementAtPosition(system, point.x, point.y, &hit);
    CFRelease(system);
    return err == kAXErrorSuccess ? hit : NULL;
}

static bool candidateAdmittable(CGWindowID wid, int *layerOut, NSString **titleOut) {
    CGRect rect;
    int layer = 0;
    if (!wid || wid == mirror.selected || !windowInfo(wid, true, true, &rect, &layer, titleOut))
        return false;
    if (layer != 0 && !companionIsFloatingLayer(layer))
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

static CGWindowID elementWindowID(AXUIElementRef element) {
    CGWindowID wid = identifier(element);
    if (!wid)
        wid = identifier((__bridge AXUIElementRef)attribute(element, kAXWindowAttribute));
    if (!wid)
        wid = identifier((__bridge AXUIElementRef)attribute(element, kAXTopLevelUIElementAttribute));
    return wid;
}

static void reportHitBlocked(AXUIElementRef element) {
    if (!owner || owner.terminated)
        return;
    pid_t pid = 0;
    if (element && AXUIElementGetPid(element, &pid) == kAXErrorSuccess &&
        pid == owner.processIdentifier && pid != getpid()) {
        CGWindowID wid = elementWindowID(element);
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
        if (owner.terminated || identifier(mirror.window) != mirror.selected)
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
        if (owner.terminated)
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
        if (owner.terminated || identifier(mirror.window) != mirror.selected)
            return;
        id closeBtn = attribute(mirror.window, kAXCloseButtonAttribute);
        if (closeBtn)
            AXUIElementPerformAction((__bridge AXUIElementRef)closeBtn, kAXPressAction);
        else
            AXUIElementPerformAction(mirror.window, CFSTR("AXCancel"));
    });
}

static bool serverFrame(CGRect *rect) {
    return windowInfo(mirror.selected, mirror.layer > 0, false, rect, NULL, NULL);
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
    NSScreen *screen = screenForDisplay(chosen);
    return screen ? windowWorkArea(area, screen.frame, screen.visibleFrame) : area;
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
    AXUIElementRef hit =
        elementAtPoint(CGPointMake(CGRectGetMidX(server), CGRectGetMidY(server)), 0.05f);
    if (!hit)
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
        AXUIElementRef element = elementAtPoint(CGEventGetLocation(event), 0);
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

// Scan on-screen windows of the owning app in front-to-back order. Keeps all of
// them in ownerRows and returns those strictly above `mirror.selected`.
static NSArray<NSDictionary *> *scanOwnerWindowsAbove(void) {
    NSMutableArray<NSDictionary *> *all = [NSMutableArray array];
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
        if (!rowBounds(row, &rect) || [row[(__bridge id)kCGWindowAlpha] doubleValue] <= 0)
            continue;
        [current addObject:number];
        [seenOnScreen addObject:number];
        [all addObject:row];
        if (!seenSelected)
            [above addObject:row];
    }
    // A minimized window or one on another Space is off screen but still
    // exists, and its mirror stays open. Only closed windows are forgotten.
    NSMutableSet<NSNumber *> *gone = [seenOnScreen mutableCopy];
    [gone minusSet:current];
    if (gone.count) {
        NSArray *existing = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
        for (NSDictionary *row in existing) {
            NSNumber *number = row[(__bridge id)kCGWindowNumber];
            if (number && [row[(__bridge id)kCGWindowOwnerPID] intValue] == owner.processIdentifier)
                [gone removeObject:number];
        }
    }
    for (NSNumber *old in gone) {
        [seenOnScreen removeObject:old];
        [spawnedChildren removeObject:old];
        [rejected removeObject:old];
        [unshareable removeObject:old];
    }
    ownerRows = all;
    return above;
}

static LayerClass layerClass(int layer) {
    return layer == 0 ? LayerNormal : companionIsFloatingLayer(layer) ? LayerFloating : LayerOther;
}

// WindowServer's parent of each window, when it has one. Loaded at run time;
// without it, attachment falls back to the Accessibility parent.
static NSDictionary *windowParents(NSArray *ids) {
    static int (*connection)(void);
    static CFTypeRef (*query)(int, CFArrayRef, int), (*windows)(CFTypeRef);
    static bool (*advance)(CFTypeRef);
    static uint32_t (*wid)(CFTypeRef), (*parent)(CFTypeRef);
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *lib = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
                           RTLD_LAZY | RTLD_LOCAL);
        if (!lib)
            return;
        connection = dlsym(lib, "SLSMainConnectionID");
        query = dlsym(lib, "SLSWindowQueryWindows");
        windows = dlsym(lib, "SLSWindowQueryResultCopyWindows");
        advance = dlsym(lib, "SLSWindowIteratorAdvance");
        wid = dlsym(lib, "SLSWindowIteratorGetWindowID");
        parent = dlsym(lib, "SLSWindowIteratorGetParentID");
    });
    if (!ids.count || !connection || !query || !windows || !advance || !wid || !parent)
        return @{};
    CFTypeRef result = query(connection(), (__bridge CFArrayRef)ids, (int)ids.count);
    CFTypeRef it = result ? windows(result) : NULL;
    NSMutableDictionary *index = [NSMutableDictionary dictionary];
    if (it) {
        while (advance(it)) {
            if (parent(it))
                index[@(wid(it))] = @(parent(it));
        }
        CFRelease(it);
    }
    if (result)
        CFRelease(result);
    return index;
}

// False when Accessibility could not answer, so an unknown window stays pending.
static bool axAttached(AXUIElementRef window, bool *attached) {
    CFTypeRef role = NULL, up = NULL;
    AXError a = AXUIElementCopyAttributeValue(window, kAXRoleAttribute, &role);
    if (a != kAXErrorSuccess)
        return false;
    id r = CFBridgingRelease(role);
    if ([r isEqual:@"AXSheet"]) {
        *attached = true;
        return true;
    }
    AXError b = AXUIElementCopyAttributeValue(window, kAXParentAttribute, &up);
    if (b == kAXErrorNoValue) {
        *attached = false;
        return true;
    }
    if (b != kAXErrorSuccess || !up)
        return false;
    id parent = CFBridgingRelease(up);
    CFTypeRef parentRole = NULL;
    AXError c = AXUIElementCopyAttributeValue((__bridge AXUIElementRef)parent, kAXRoleAttribute,
                                              &parentRole);
    if (c != kAXErrorSuccess)
        return false;
    id pr = parentRole ? CFBridgingRelease(parentRole) : nil;
    *attached = [pr isEqual:@"AXWindow"];
    return true;
}

// False when Accessibility could not answer, so an unknown window is not
// mistaken for a document.
static bool axDialog(AXUIElementRef window, bool *dialog) {
    CFTypeRef modal = NULL, subrole = NULL;
    AXError a = AXUIElementCopyAttributeValue(window, kAXModalAttribute, &modal);
    AXError b = AXUIElementCopyAttributeValue(window, kAXSubroleAttribute, &subrole);
    bool known = (a == kAXErrorSuccess || a == kAXErrorNoValue || a == kAXErrorAttributeUnsupported) &&
                 (b == kAXErrorSuccess || b == kAXErrorNoValue || b == kAXErrorAttributeUnsupported);
    id m = modal ? CFBridgingRelease(modal) : nil;
    id s = subrole ? CFBridgingRelease(subrole) : nil;
    *dialog = [m boolValue] || [s isEqual:@"AXDialog"] || [s isEqual:@"AXSystemDialog"];
    return known;
}

// Give every detached window the app opened during this session its own viewer.
static void spawnNewWindows(void) {
    if (mirror.layer != 0)
        return;
    NSMutableArray<NSDictionary *> *fresh = [NSMutableArray array];
    for (NSDictionary *row in ownerRows) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        SpawnCandidate c = {.mirrorNormal = true,
                            .preexisting = [preexisting containsObject:number],
                            .handled = [spawnedChildren containsObject:number] ||
                                       [rejected containsObject:number],
                            .layer = layerClass([row[(__bridge id)kCGWindowLayer] intValue])};
        if (spawnPending(c))
            [fresh addObject:row];
    }
    if (!fresh.count)
        return;
    NSDictionary *parents = windowParents([fresh valueForKey:(__bridge NSString *)kCGWindowNumber]);
    NSMutableDictionary<NSNumber *, id> *listed = [NSMutableDictionary dictionary];
    NSMutableArray *exposed =
        [NSMutableArray arrayWithArray:attribute(mirror.app, kAXWindowsAttribute) ?: @[]];
    for (id key in @[ (__bridge id)kAXFocusedWindowAttribute, (__bridge id)kAXMainWindowAttribute ]) {
        id item = attribute(mirror.app, (__bridge CFStringRef)key);
        if (item)
            [exposed addObject:item];
    }
    for (id item in exposed) {
        CGWindowID wid = identifier((__bridge AXUIElementRef)item);
        if (wid)
            listed[@(wid)] = item;
    }
    for (NSDictionary *row in fresh) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        if (parents[number]) {
            [rejected addObject:number]; // WindowServer attaches it to another window.
            continue;
        }
        AXUIElementRef window = (__bridge AXUIElementRef)listed[number];
        if (!window)
            continue;
        bool dialog = false;
        bool known = axDialog(window, &dialog);
        if (!known && !dialog)
            continue; // Metadata unavailable: decide on a later pass.
        if (dialog) {
            [rejected addObject:number];
            continue;
        }
        bool attached = false;
        if (!attached && !axAttached(window, &attached))
            continue; // Metadata unavailable: decide on a later pass.
        SpawnCandidate c = {.mirrorNormal = true,
                            .attached = attached,
                            .dialog = dialog,
                            .exposed = true,
                            .layer = layerClass([row[(__bridge id)kCGWindowLayer] intValue])};
        SpawnKind kind = spawnKind(c);
        if (kind == SpawnNone) {
            // Attached windows and dialogs stay with their own window.
            [rejected addObject:number];
            continue;
        }
        [spawnedChildren addObject:number];
        spawnChildWindow(number.unsignedIntValue, kind == SpawnFloat,
                         row[(__bridge id)kCGWindowName]);
    }
}

// Resolve inline attached UI (sheets, dialogs, popups).
static NSDictionary<NSNumber *, NSValue *> *companions(CGRect parent) {
    if (!mirror.window || owner.terminated) {
        mirror.wasFocused = false;
        mirror.modal = 0;
        return @{};
    }
    NSArray<NSDictionary *> *above = scanOwnerWindowsAbove();
    spawnNewWindows();
    if (!owner.active) {
        mirror.wasFocused = false;
        mirror.modal = 0;
        return @{};
    }
    AXUIElementRef key = (__bridge AXUIElementRef)attribute(mirror.app, kAXFocusedWindowAttribute);
    CGWindowID focusedWid = identifier(key);
    if (focusedWid == mirror.selected) {
        mirror.modal = 0;
    } else if (focusedWid && mirror.wasFocused &&
               ([attribute(key, kAXModalAttribute) boolValue] ||
                [attribute(key, kAXRoleAttribute) isEqual:@"AXSheet"] ||
                [attribute(key, kAXSubroleAttribute) isEqual:@"AXDialog"])) {
        mirror.modal = focusedWid;
    }

    NSMutableDictionary *result = [NSMutableDictionary dictionary];
    for (NSDictionary *row in above) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        CGRect rect;
        if (!rowBounds(row, &rect))
            continue;
        int layer = [row[(__bridge id)kCGWindowLayer] intValue];
        CGRect chosen = companionIsPopupLayer(layer) ? popupRect(rect) : rect;
        CompanionCandidate candidate = {
            .wid = number.unsignedIntValue,
            .layer = layer,
            .rect = chosen,
            .unshareable = [unshareable containsObject:number],
        };
        CompanionAction decision =
            classifyCompanion(candidate, parent, mirror.selected, focusedWid, mirror.modal);
        switch (decision) {
        case CompanionIgnore:
            break;
        case CompanionComposite:
            result[number] = [NSValue valueWithRect:chosen];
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
        frostlightRecord(RECORD_END, NULL, 0);
        frostlightExit(0);
    }
    if (CGRectIsEmpty(rect))
        return;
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

// Stage controllable layer-0 app windows onto a secondary 3840x2560 (1920x1280 @2x)
// virtual display so they can resize freely at Retina scale without hitting the
// primary screen's Dock/visibleFrame ceiling or being occluded by desktop windows.
static void stageWindowIfEligible(void) {
    if (!mirror.window || mirror.layer != 0 ||
        [attribute(mirror.window, CFSTR("AXFullScreen")) boolValue])
        return;
    CGRect current, server;
    if (!windowFrame(&current) || !serverFrame(&server) || CGRectIsEmpty(server))
        return;
    CGDirectDisplayID stageID = createWindowStage(3840, 2560);
    if (!stageID)
        return;
    CGRect stageBounds = CGRectZero;
    for (int i = 0; i < 20; i++) {
        if (CGDisplayIsOnline(stageID) && CGDisplayIsActive(stageID)) {
            stageBounds = CGDisplayBounds(stageID);
            if (!CGRectIsEmpty(stageBounds))
                break;
        }
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.015]];
    }
    if (CGRectIsEmpty(stageBounds))
        return;
    NSScreen *stageScreen = screenForDisplay(stageID);
    CGRect area = stageScreen
                      ? windowWorkArea(stageBounds, stageScreen.frame, stageScreen.visibleFrame)
                      : CGRectMake(stageBounds.origin.x, stageBounds.origin.y + 30.,
                                   stageBounds.size.width, MAX(1., stageBounds.size.height - 30.));
    CGRect axArea = accessibilityArea(area, server, current);
    CGPoint targetOrigin = CGPointMake(axArea.origin.x + 20., axArea.origin.y + 20.);
    setWindowValue(kAXPositionAttribute, kAXValueCGPointType, &targetOrigin);
    for (int i = 0; i < 12; i++) {
        CGRect moved;
        if (serverFrame(&moved) && CGRectIntersectsRect(moved, stageBounds)) {
            shared.bounds = moved;
            return;
        }
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.015]];
    }
}

void startWindow(SCWindow *target, int rate, bool allowed) {
    mirror = (MirrorState){.selected = target.windowID, .layer = (int)target.windowLayer};
    shared = (SharedState){.bounds = target.frame};
    owner = [NSRunningApplication
        runningApplicationWithProcessIdentifier:target.owningApplication.processID];
    if (!owner)
        fail(@"Application closed");
    secondary = [NSSet set];
    seenOnScreen = [NSMutableSet set];
    spawnedChildren = [NSMutableSet set];
    rejected = [NSMutableSet set];
    unshareable = [NSMutableSet set];
    scanOwnerWindowsAbove();
    preexisting = [seenOnScreen mutableCopy];
    // Windows that exist but are minimized or on another Space were open too.
    NSArray *existing = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    for (NSDictionary *row in existing) {
        NSNumber *number = row[(__bridge id)kCGWindowNumber];
        if (number && [row[(__bridge id)kCGWindowOwnerPID] intValue] == owner.processIdentifier)
            [preexisting addObject:number];
    }
    if (allowed) {
        attachInput();
        stageWindowIfEligible();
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
                                          if (sessionLocked()) {
                                              [timer invalidate];
                                              frostlightReconnect();
                                              return;
                                          }
                                          trackWindow();
                                      }];
    startReader(0, control);
}
