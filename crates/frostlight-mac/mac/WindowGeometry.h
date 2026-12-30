#pragma once
#include <CoreGraphics/CoreGraphics.h>
#include <math.h>

// AppKit uses a bottom-left origin. AX and WindowServer use the top left
// of the primary display, including when another screen is above it.
static inline CGRect windowCoordinates(CGRect frame, CGFloat primaryHeight) {
    frame.origin.y = primaryHeight - CGRectGetMaxY(frame);
    return frame;
}

// Remote display transitions can leave AppKit with a stale desktop origin.
// Only take local work-area insets from AppKit.
static inline CGRect windowWorkArea(CGRect bounds, CGRect frame, CGRect visible) {
    if (!CGSizeEqualToSize(bounds.size, frame.size) || CGRectIsEmpty(visible) ||
        !CGRectContainsRect(frame, visible))
        return bounds;
    return CGRectMake(bounds.origin.x + (visible.origin.x - frame.origin.x),
                      bounds.origin.y + (CGRectGetMaxY(frame) - CGRectGetMaxY(visible)),
                      visible.size.width, visible.size.height);
}

// During Apple Screen Sharing, AX and WindowServer can disagree on the
// origin. Use the same window as an anchor for both coordinate systems.
static inline CGRect accessibilityArea(CGRect area, CGRect server, CGRect ax) {
    return CGRectOffset(area, ax.origin.x - server.origin.x, ax.origin.y - server.origin.y);
}

static inline CGSize fitWindow(CGSize size, CGRect area) {
    CGFloat scale = fmin(1, fmin(area.size.width / size.width, area.size.height / size.height));
    return CGSizeMake(fmax(1, floor(size.width * scale)), fmax(1, floor(size.height * scale)));
}

static inline CGPoint windowOrigin(CGPoint origin, CGSize size, CGRect area) {
    return CGPointMake(fmax(CGRectGetMinX(area), fmin(origin.x, CGRectGetMaxX(area) - size.width)),
                       fmax(CGRectGetMinY(area), fmin(origin.y, CGRectGetMaxY(area) - size.height)));
}

// If the app clamps just one dimension, match the other once. Never fight
// a fixed-size window or enlarge beyond the available desktop.
static inline CGSize constrainedWindow(CGSize wanted, CGSize actual, CGRect area) {
    bool width = fabs(wanted.width - actual.width) > 1;
    bool height = fabs(wanted.height - actual.height) > 1;
    if (width && !height)
        actual.height = fmin(area.size.height, round(actual.width * wanted.height / wanted.width));
    if (height && !width)
        actual.width = fmin(area.size.width, round(actual.height * wanted.width / wanted.height));
    return actual;
}

// Popup menu windows on macOS often pad CGWindowBounds with invisible shadow
// margins (up to ~75 pt per side). Prefer the tighter AX menu bounds when they
// sit inside the server window so an in-bounds menu does not expand the mirror.
static inline CGRect popupBounds(CGRect server, CGRect ax) {
    if (!CGRectIsEmpty(ax) && CGRectContainsRect(CGRectInset(server, -1, -1), ax))
        return CGRectIntersection(server, ax);
    return server;
}

static inline CGRect groupCaptureRect(CGRect group, CGRect display) {
    CGRect clipped = CGRectIntersection(group, display);
    return CGRectIsEmpty(clipped) ? group : clipped;
}

// Floating and modal panel layers (e.g. QuickLook previews, inspectors, HUDs)
// sit above normal layer-0 document windows and below popup menus.
static inline bool companionIsFloatingLayer(int layer) {
    return layer >= kCGFloatingWindowLevel && layer < kCGPopUpMenuWindowLevel;
}

static inline bool companionIsPopupLayer(int layer) {
    return layer >= kCGPopUpMenuWindowLevel;
}

typedef enum {
    CompanionIgnore = 0,
    CompanionComposite = 1,
} CompanionAction;

typedef struct {
    uint32_t wid;
    int layer;
    CGRect rect;
    bool unshareable;
} CompanionCandidate;

// Pure policy for compositing modals and popups inline. Detached windows get
// their own viewers through spawnKind().
static inline CompanionAction classifyCompanion(CompanionCandidate c, CGRect parent,
                                                uint32_t selected, uint32_t focusedWid,
                                                uint32_t modalWid) {
    if (!c.wid || c.wid == selected || CGRectIsEmpty(c.rect))
        return CompanionIgnore;
    bool isModal = modalWid != 0 && c.wid == modalWid;
    bool overlaps = CGRectIntersectsRect(parent, c.rect);
    bool groupFocused = (focusedWid == selected) || (modalWid != 0 && focusedWid == modalWid);
    if (!groupFocused || c.unshareable)
        return CompanionIgnore;
    if (isModal)
        return CompanionComposite;
    if (companionIsPopupLayer(c.layer) && overlaps)
        return CompanionComposite;
    return CompanionIgnore;
}

// Separate viewers for detached windows the app opens during a session.
typedef enum { SpawnNone, SpawnTile, SpawnFloat } SpawnKind;
typedef enum { LayerNormal, LayerFloating, LayerOther } LayerClass;

typedef struct {
    bool mirrorNormal; // this mirror shows a normal window
    bool preexisting;  // on screen when the session started
    bool handled;      // already decided in this session
    bool attached;     // belongs to another window
    bool dialog;       // a dialog, which stays with inline compositing
    bool exposed;      // Accessibility lists it as a top-level window
    LayerClass layer;
} SpawnCandidate;

// Whether a window may still be spawned, before asking Accessibility.
static inline bool spawnPending(SpawnCandidate c) {
    return c.mirrorNormal && !c.preexisting && !c.handled && !c.attached && !c.dialog &&
           c.layer != LayerOther;
}

// Neither position, stacking, focus nor the input that opened it matters.
static inline SpawnKind spawnKind(SpawnCandidate c) {
    if (!spawnPending(c) || !c.exposed)
        return SpawnNone;
    return c.layer == LayerFloating ? SpawnFloat : SpawnTile;
}
