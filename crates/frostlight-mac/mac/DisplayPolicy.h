#pragma once
#include <stdbool.h>
#include <stdint.h>

// Observed High Performance Screen Sharing virtual display on macOS 27.
// Only used to defer desktop placement. This is not a trust decision.
static inline bool appleShareDisplay(uint32_t vendor, uint32_t product) {
    return vendor == 0x6161706c && product == 0x1234;
}

// One tick per second. A sleeping display is inactive by design. Keep its
// owner alive and give WindowServer time to restore the layout after wake.
typedef struct {
    unsigned failures, settling;
} DesktopWatch;

static inline bool desktopPaused(DesktopWatch *watch, bool sleeping) {
    if (sleeping) {
        watch->failures = 0;
        watch->settling = 3;
        return true;
    }
    if (watch->settling) {
        watch->settling--;
        return true;
    }
    return false;
}

static inline bool desktopFailed(DesktopWatch *watch, bool primary) {
    if (primary)
        watch->failures = 0;
    else
        watch->failures++;
    return watch->failures >= 8;
}

// The main mirror binds one display and one point-to-pixel transform per
// greeting. An explicit virtual display and window captures never follow it.
typedef struct {
    uint32_t id;
    int width, height;
} MainTarget;

// During a display handoff there may briefly be no unambiguous primary.
// Never substitute an arbitrary online monitor for the requested desktop.
static inline uint32_t uniquePrimary(const uint32_t *ids, uint32_t count,
                                     bool (*isPrimary)(uint32_t)) {
    uint32_t primary = 0;
    for (uint32_t i = 0; i < count; i++) {
        if (!isPrimary(ids[i]))
            continue;
        if (primary)
            return 0;
        primary = ids[i];
    }
    return primary;
}

static inline bool sameMain(MainTarget bound, MainTarget current) {
    return !bound.id || (bound.id == current.id && bound.width == current.width &&
                         bound.height == current.height);
}

static inline bool mainSize(MainTarget target, int limit, int *width, int *height) {
    if (target.width <= 0 || target.height <= 0)
        return false;
    int64_t maxWidth = (int64_t)limit * target.width / target.height;
    if (*width > maxWidth)
        *width = (int)maxWidth;
    *width &= ~1;
    *height = (int)((int64_t)*width * target.height / target.width) & ~1;
    return *width >= 2 && *height >= 2;
}

static inline bool mainChanged(unsigned *misses, bool matches) {
    // Ignore a single transient topology sample, including a null display ID.
    *misses = matches ? 0 : *misses + 1;
    return *misses >= 2;
}

// Button and wheel commands follow a separate normalized pointer move.
// If the move was discarded, never use the previous coordinates.
typedef enum { IgnoreInput, PostInput, ReleaseInPlace } InputAction;

static inline InputAction mainAction(bool acknowledged, bool ready, bool *positioned,
                                     uint8_t kind, int down) {
    if (!ready || !acknowledged)
        *positioned = false;
    if (!acknowledged)
        return IgnoreInput;
    if (!ready || (!*positioned && (kind == 'B' || kind == 'W')))
        return (kind == 'B' || kind == 'K') && !down ? ReleaseInPlace : IgnoreInput;
    if (kind == 'M')
        *positioned = true;
    return PostInput;
}

#ifdef __OBJC__
void mainFrameAcknowledged(void);
InputAction mainInputAction(uint8_t kind, int down);
bool mainMirrorReady(void);
bool retryMainMirror(void);
#endif
