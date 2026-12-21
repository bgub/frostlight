#import "Host.h"
#import "DisplayPolicy.h"

static CGEventFlags modifiers(int mask) {
    return ((mask & SHIFT) ? kCGEventFlagMaskShift : 0) |
           ((mask & CONTROL) ? kCGEventFlagMaskControl : 0) |
           ((mask & OPTION) ? kCGEventFlagMaskAlternate : 0) |
           ((mask & COMMAND) ? kCGEventFlagMaskCommand : 0);
}

// Called on the session's serial input thread.
bool postInput(CGDirectDisplayID screen, uint8_t kind, int a, int b, int c, int m) {
    @autoreleasepool {
        // Never redirect a press from a stale frame to another monitor.
        // Allow releases through, including the reader's disconnect reset.
        static int drag = -1;
        static CGPoint point;
        InputAction action = mainInputAction(kind, b);
        if (action == IgnoreInput)
            return false;
        if (action == ReleaseInPlace && kind == 'B') {
            // The old point may now hit an unrelated display. Release where
            // macOS currently has the pointer, without warping it back.
            CGEventRef current = CGEventCreate(NULL);
            if (!current)
                return false;
            point = CGEventGetLocation(current);
            CFRelease(current);
        }
        const CGEventType press[] = {kCGEventLeftMouseDown, kCGEventRightMouseDown,
                                     kCGEventOtherMouseDown};
        const CGEventType release[] = {kCGEventLeftMouseUp, kCGEventRightMouseUp, kCGEventOtherMouseUp};
        const CGEventType move[] = {kCGEventLeftMouseDragged, kCGEventRightMouseDragged,
                                    kCGEventOtherMouseDragged};
        CGEventRef e = NULL;
        if (kind == 'K' && a >= 0 && a < 128) {
            e = CGEventCreateKeyboardEvent(NULL, a, b);
            if (e && c)
                CGEventSetIntegerValueField(e, kCGKeyboardEventAutorepeat, 1);
        } else if (kind == 'M' && (unsigned)a <= 65535 && (unsigned)b <= 65535) {
            CGRect bounds = inputBounds(screen);
            point = CGPointMake(bounds.origin.x + a * (bounds.size.width - 1) / 65535.,
                                bounds.origin.y + b * (bounds.size.height - 1) / 65535.);
            e = CGEventCreateMouseEvent(NULL, drag < 0 ? kCGEventMouseMoved : move[drag], point,
                                        MAX(0, drag));
        } else if (kind == 'B' && a >= 0 && a < 3) {
            e = CGEventCreateMouseEvent(NULL, b ? press[a] : release[a], point, a);
            if (e)
                CGEventSetIntegerValueField(e, kCGMouseEventClickState, c);
        } else if (kind == 'W') {
            e = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 2, a, b);
        }
        if (!e)
            return false;
        if (kind == 'W' && !screen)
            CGEventSetLocation(e, point);
        CGEventSetFlags(e, modifiers(m));
        bool posted = deliverInput(e, kind, b != 0);
        CFRelease(e);
        if (posted && kind == 'B') {
            if (b)
                drag = a;
            else if (drag == a)
                drag = -1;
        }
        return posted;
    }
}

bool testInput(void) {
    CGEventRef e = CGEventCreateKeyboardEvent(NULL, 8, true);
    CGEventSetFlags(e, modifiers(8));
    BOOL ok = CGEventGetFlags(e) == kCGEventFlagMaskCommand &&
              CGEventGetIntegerValueField(e, kCGKeyboardEventKeycode) == 8;
    CFRelease(e);
    return ok;
}
