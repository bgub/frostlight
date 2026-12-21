#pragma once
#include <stdbool.h>
#include <stddef.h>

enum { FRAME_CREDITS = 4 };

static inline double spatialBurstLimit(int ceiling) {
    double limit = ceiling * 125000. * 0.08;
    return limit < 48000 ? 48000 : limit;
}

// Only low-pass an active motion burst once an unfiltered frame in that burst
// is large enough to matter. Small animations (like a blinking cursor fade)
// stay sharp instead of triggering a full-screen blur/refine cycle.
static inline int spatialFilterLevel(int level, bool moving, bool *filtering,
                                     size_t burstBytes, int ceiling) {
    if (!level || !moving) {
        *filtering = false;
        return 0;
    }
    if (!*filtering && (double)burstBytes >= spatialBurstLimit(ceiling) * 0.5)
        *filtering = true;
    return *filtering ? level : 0;
}

// FROST2 feedback runs on the serial input reader. An isolated keyframe,
// decoder pause or late ACK must not dominate the next half-second.
typedef struct {
    int samples, delayed;
    double since, ack, maxAck, decode, maxDecode, bytes, maxBytes;
} FeedbackWindow;

typedef struct {
    int ceiling, mbps, fps, clear, level, stable, severe;
    double baseUs, last;
    FeedbackWindow window;
} AdaptiveRate;

static inline AdaptiveRate initialRate(int ceiling) {
    return (AdaptiveRate){.ceiling = ceiling, .mbps = ceiling, .fps = 60};
}

static inline void observeFrame(AdaptiveRate *r, double now, double ackUs, double decodeUs,
                                double queuedUs, double bytes) {
    FeedbackWindow *w = &r->window;
    if (!w->samples || now - r->last > 2.0) {
        if (now - r->last > 2.0) {
            r->stable = 0;
            r->baseUs = 0;
            r->clear = 0;
        }
        *w = (FeedbackWindow){.since = now};
    }
    if (now - r->last > 0.65)
        r->severe = 0;
    r->last = now;
    // Use only local intervals. The remaining time also contains SSH,
    // serialization and decoder queueing, so it isn't a pure network RTT.
    double path = ackUs - decodeUs;
    if (!r->baseUs || path < r->baseUs)
        r->baseUs = path;
    w->delayed += queuedUs >= 20000 || path > r->baseUs + 20000;
    // A large IDR can release several ACKs together. Waiting for half a
    // second of ACK arrivals here can let another entire burst through.
    double burstLimit = spatialBurstLimit(r->ceiling);
    if (ackUs >= 250000 && bytes > burstLimit / 2) {
        if (++r->severe >= 3) {
            r->level = 2;
            r->stable = r->severe = 0;
        }
    } else {
        r->severe = 0;
    }
    w->samples++;
    w->ack += ackUs;
    w->decode += decodeUs;
    w->bytes += bytes;
    if (ackUs > w->maxAck)
        w->maxAck = ackUs;
    if (decodeUs > w->maxDecode)
        w->maxDecode = decodeUs;
    if (bytes > w->maxBytes)
        w->maxBytes = bytes;
    double elapsed = now - w->since;
    if (elapsed < 0.5 || w->samples < 4)
        return;

    int n = w->samples - 1;
    double ack = (w->ack - w->maxAck) / n;
    double decode = (w->decode - w->maxDecode) / n;
    double meanBytes = (w->bytes - w->maxBytes) / n;
    // Keep headroom for decode and for the fixed four-frame credit window.
    // A stable long path can warrant fewer frames without reducing quality.
    double possible = 60;
    if (decode * possible > 900000)
        possible = 900000 / decode;
    if (ack * possible > FRAME_CREDITS * 950000)
        possible = FRAME_CREDITS * 950000 / ack;
    int target = possible < 10 ? 10 : (int)possible;
    if (target < r->fps - 2)
        r->fps = target;
    else if (target > r->fps)
        r->fps += target - r->fps > 5 ? 5 : target - r->fps;

    // Sparse desktops may spend more per change. Compare typical payload
    // against the slower of actual ACK cadence and planned submission rate.
    double period = elapsed / n;
    if (period < 1. / r->fps)
        period = 1. / r->fps;
    double budget = r->mbps * 125000. * period;
    bool excessive = meanBytes > budget * 1.25;
    // A saturated connection can be slow from the first ACK, leaving no
    // faster baseline. Look for large bursts even at the cadence floor.
    bool bursts = ack >= 200000 && meanBytes > 2. * r->ceiling * 125000. / r->fps;
    bool congested = (w->delayed * 3 >= w->samples || bursts) && meanBytes > budget * 0.5;
    // Spatial filtering costs detail. Reserve it for repeated large access
    // units on a slow path, and require several healthy windows to step up.
    // Measure recovery against excess delay over baseUs so a healthy remote RTT
    // does not trap spatial filtering above zero.
    double excessAck = ack > r->baseUs ? ack - r->baseUs : 0;
    if (ack >= 150000 && meanBytes > burstLimit && period < 0.65) {
        if (r->level < 2)
            r->level++;
        r->stable = 0;
    } else if (r->level && excessAck < 80000 && meanBytes < burstLimit / 2 && !congested && !excessive) {
        if (++r->stable >= 6) {
            r->level--;
            r->stable = 0;
        }
    } else {
        r->stable = 0;
    }
    if (excessive || congested) {
        int floor = r->ceiling < 2 ? r->ceiling : 2;
        r->mbps = r->mbps * 3 / 4;
        if (r->mbps < floor)
            r->mbps = floor;
        r->clear = 0;
    } else if (w->delayed * 5 < w->samples && meanBytes <= budget * 1.1) {
        if (++r->clear >= 2) {
            r->mbps += 1 + r->ceiling / 12;
            if (r->mbps > r->ceiling)
                r->mbps = r->ceiling;
            r->clear = 0;
        }
    } else {
        r->clear = 0;
    }
    // Slowly forget an old minimum if routing changes during a long session.
    r->baseUs += elapsed * 2000;
    w->samples = 0;
}

// Native 60 Hz capture is already paced by ScreenCaptureKit. Never delay
// the first change after idle, and keep any additional wait under one period.
static inline double frameDelay(int fps, double last, double now) {
    if (fps >= 60 || fps <= 0 || last <= 0)
        return 0;
    double delay = last + 1. / fps - now;
    return delay > 0 ? delay : 0;
}

// A filtered final surface must be replaced with its original after the
// pipeline drains. A newer capture always wins without waiting for credits.
typedef enum { StopRefining, RetryOriginal, SendOriginal } Refinement;

static inline Refinement refineAction(bool pending, bool ready, bool filtered) {
    if (pending)
        return StopRefining;
    if (ready)
        return SendOriginal;
    return filtered ? RetryOriginal : StopRefining;
}
