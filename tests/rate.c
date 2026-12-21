#include "../crates/frostlight-mac/mac/Rate.h"
#include <assert.h>

static void feed(AdaptiveRate *r, int count, double interval, int ack, int decode, int queue, int bytes) {
    for (int i = 0; i < count; i++) {
        observeFrame(r, r->last + interval, ack, decode, queue, bytes);
        assert(r->level >= 0 && r->level <= 2);
        assert(r->fps >= 10 && r->fps <= 60);
        assert(r->mbps >= (r->ceiling < 2 ? 1 : 2) && r->mbps <= r->ceiling);
    }
}

static void spatialTests(void) {
    AdaptiveRate r = initialRate(8);
    // An isolated keyframe followed by delayed, small updates stays native.
    feed(&r, 1, 0.8, 800000, 20000, 0, 820000);
    feed(&r, 3, 0.01, 800000, 20000, 0, 10000);
    assert(r.level == 0);
    // A whole credit window can arrive together after a link stall.
    feed(&r, 2, 0.01, 800000, 20000, 0, 50000);
    assert(r.level == 0);
    feed(&r, 1, 0.01, 800000, 20000, 0, 50000);
    assert(r.level == 2);
    feed(&r, 1, 3., 12000, 4000, 0, 1000);
    feed(&r, 31, 0.1, 12000, 4000, 0, 1000);
    assert(r.level == 2);
    feed(&r, 10, 0.1, 12000, 4000, 0, 1000);
    assert(r.level == 1);
    feed(&r, 50, 0.1, 12000, 4000, 0, 1000);
    assert(r.level == 0);
    r = initialRate(8);
    feed(&r, 4, 0.2, 180000, 10000, 0, 120000);
    assert(r.level == 1);
    feed(&r, 4, 0.2, 180000, 10000, 0, 120000);
    assert(r.level == 2);

    r = initialRate(8);
    feed(&r, 10, 0.8, 300000, 10000, 0, 120000);
    assert(r.level == 0);

    // A healthy remote RTT (~100ms) must still allow spatial filtering to recover.
    r = initialRate(8);
    feed(&r, 4, 0.2, 220000, 10000, 0, 120000);
    assert(r.level == 1);
    feed(&r, 1, 3., 105000, 5000, 0, 1000);
    feed(&r, 50, 0.1, 105000, 5000, 0, 1000);
    assert(r.level == 0);

    // Small animations (such as a blinking cursor fade) must not engage spatial
    // filtering even when level > 0, while a heavy scroll burst engages and holds
    // filtering until motion stops.
    bool filtering = false;
    assert(spatialFilterLevel(2, false, &filtering, 0, 8) == 0 && !filtering);
    assert(spatialFilterLevel(2, true, &filtering, 1200, 8) == 0 && !filtering);
    assert(spatialFilterLevel(2, true, &filtering, 12000, 8) == 0 && !filtering);
    assert(spatialFilterLevel(2, true, &filtering, 45000, 8) == 2 && filtering);
    assert(spatialFilterLevel(2, true, &filtering, 5000, 8) == 2 && filtering);
    assert(spatialFilterLevel(2, false, &filtering, 45000, 8) == 0 && !filtering);
    assert(spatialFilterLevel(2, true, &filtering, 1000, 8) == 0 && !filtering);

    // The pending original survives a busy first timer. A newer sample
    // cancels it, and ordinary refinements never wait for credits.
    assert(refineAction(false, false, true) == RetryOriginal);
    assert(refineAction(false, true, true) == SendOriginal);
    assert(refineAction(true, false, true) == StopRefining);
    assert(refineAction(false, false, false) == StopRefining);
}

static void feedbackTests(void) {
    AdaptiveRate r = initialRate(8);
    for (int i = 0; i < 5; i++) {
        feed(&r, 59, 1. / 60, 18000, 4000, 0, 15000);
        feed(&r, 1, 1. / 60, 600000, 240000, 70000, 2000000);
    }
    assert(r.mbps == 8 && r.fps == 60);
    // A high but stable RTT limits cadence without stealing bitrate.
    r = initialRate(8);
    feed(&r, 100, 1. / 38, 100000, 4000, 0, 12000);
    assert(r.fps == 38 && r.mbps == 8);
    r = initialRate(8);
    feed(&r, 100, 1. / 30, 45000, 30000, 0, 24000);
    assert(r.fps == 30 && r.mbps == 8);

    r = initialRate(8);
    feed(&r, 32, 1. / 60, 12000, 4000, 0, 12000);
    AdaptiveRate queued = r;
    feed(&queued, 32, 1. / 60, 12000, 4000, 25000, 12000);
    assert(queued.mbps == 6);
    feed(&r, 32, 1. / 60, 44000, 4000, 0, 12000);
    assert(r.mbps == 6 && r.fps == 60);
    r = initialRate(8);
    feed(&r, 32, 1. / 60, 12000, 4000, 0, 24000);
    assert(r.mbps == 6);
    feed(&r, 32, 1. / 60, 12000, 4000, 0, 2000);
    assert(r.mbps == 6); // One clear window cannot undo a reduction.
    feed(&r, 32, 1. / 60, 12000, 4000, 0, 2000);
    assert(r.mbps == 7);

    r = initialRate(8);
    feed(&r, 20, 0.8, 220000, 5000, 0, 250000);
    assert(r.mbps == 8); // Sparse changes leave ample bandwidth.
    feed(&r, 1, 3., 12000, 4000, 0, 1000);
    assert(r.window.samples == 1 && r.baseUs == 8000);
    r = initialRate(8);
    feed(&r, 4, 0.3, 500000, 90000, 0, 300000);
    assert(r.fps == 10 && r.mbps == 6);
    feed(&r, 16, 0.3, 500000, 90000, 0, 300000);
    assert(r.fps == 10 && r.mbps == 2);
    feed(&r, 720, 1. / 60, 12000, 4000, 0, 1000);
    assert(r.fps == 60 && r.mbps == 8);

    for (int ceiling = 1; ceiling <= 100; ceiling++) {
        r = initialRate(ceiling);
        feed(&r, 120, 0.1, 450000, 110000, 30000, 3000000);
        assert(r.fps == 10 && r.mbps == (ceiling < 2 ? 1 : 2));
        feed(&r, 1000, 1. / 60, 12000, 4000, 0, 1000);
        assert(r.fps == 60 && r.mbps == ceiling);
    }
    assert(frameDelay(60, 5, 5.001) == 0 && frameDelay(10, 5, 6) == 0);
    assert(frameDelay(10, 5, 5.01) > 0.089 && frameDelay(10, 5, 5.01) < 0.091);
}

int main(void) {
    feedbackTests();
    spatialTests();
}
