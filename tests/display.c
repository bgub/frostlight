#include "../crates/frostlight-mac/mac/DisplayPolicy.h"
#include <assert.h>

static void sleepAndWake(void) {
    DesktopWatch watch = {0};
    // Before the fix the agent exited on the eighth inactive tick and
    // WindowServer refused to recreate its display until the next wake.
    for (int i = 0; i < 7; i++)
        assert(!desktopFailed(&watch, false));
    for (int second = 0; second < 3819; second++)
        assert(desktopPaused(&watch, true));
    assert(!watch.failures);
    // Allow ten seconds after wake before the restored monitor becomes primary.
    for (int second = 0; second < 10; second++)
        if (!desktopPaused(&watch, false))
            assert(!desktopFailed(&watch, false));
    assert(!desktopPaused(&watch, false));
    assert(!desktopFailed(&watch, true));
    // Still recover from a genuinely broken display while awake.
    for (int i = 1; i <= 8; i++)
        assert(desktopFailed(&watch, false) == (i == 8));
}

static bool sharePrimary(uint32_t id) { return id == 214; }
static bool ambiguous(uint32_t id) { return id != 0; }

static void selectPrimary(void) {
    // The cached main (167) is offline while Apple owns primary 214.
    const uint32_t displays[] = {3, 214};
    assert(uniquePrimary(displays, 0, sharePrimary) == 0);
    assert(uniquePrimary(displays, 1, sharePrimary) == 0);
    assert(uniquePrimary(displays + 1, 1, sharePrimary) == 214);
    assert(uniquePrimary(displays, 2, sharePrimary) == 214);
    assert(uniquePrimary(displays, 2, ambiguous) == 0);
}

static void followPrimary(void) {
    MainTarget hp = {3, 1920, 1080}, desktop = {115, 1440, 932}, missing = {0};
    unsigned misses = 0;
    int w = 2880, h;
    assert(mainSize(hp, 4096, &w, &h) && h == 1620);
    // 20:28:12 wake and HP capture. 20:28:22 desktop reappears.
    for (int tick = 0; tick < 40; tick++)
        assert(!mainChanged(&misses, sameMain(hp, hp)));
    assert(!mainChanged(&misses, sameMain(hp, missing)));
    assert(!mainChanged(&misses, sameMain(hp, hp)));
    assert(!mainChanged(&misses, sameMain(hp, desktop)));
    assert(mainChanged(&misses, sameMain(hp, desktop)));
    assert(mainSize(desktop, 4096, &w, &h) && h == 1864);
    assert(!sameMain(desktop, (MainTarget){116, 1440, 932}));
    assert(!sameMain(desktop, (MainTarget){115, 1920, 1080}));
    assert(!sameMain(desktop, missing));
    assert(sameMain(missing, desktop)); // not a main mirror
    assert(!mainSize(missing, 4096, &w, &h));
    assert(mainSize((MainTarget){3, 1080, 1920}, 4096, &w, &h) && w == 2304 && h == 4096);
    assert(!mainChanged(&misses, true));
    assert(!mainChanged(&misses, sameMain(desktop, missing)));
    assert(mainChanged(&misses, sameMain(desktop, missing)));
}

static void staleInput(void) {
    bool positioned = false;
    assert(mainAction(false, true, &positioned, 'M', 1) == IgnoreInput);
    assert(mainAction(false, true, &positioned, 'K', 0) == IgnoreInput);
    assert(mainAction(true, true, &positioned, 'M', 1) == PostInput);
    assert(mainAction(true, true, &positioned, 'B', 1) == PostInput);
    assert(mainAction(true, false, &positioned, 'K', 1) == IgnoreInput);
    assert(mainAction(true, false, &positioned, 'K', 0) == ReleaseInPlace);
    assert(mainAction(true, false, &positioned, 'B', 0) == ReleaseInPlace);
    assert(mainAction(true, false, &positioned, 'M', 1) == IgnoreInput);
    assert(mainAction(true, true, &positioned, 'B', 1) == IgnoreInput);
    assert(mainAction(true, true, &positioned, 'W', 1) == IgnoreInput);
    assert(mainAction(true, true, &positioned, 'M', 1) == PostInput);
    assert(mainAction(true, true, &positioned, 'W', 1) == PostInput);
}

int main(void) {
    assert(appleShareDisplay(0x6161706c, 0x1234));
    assert(!appleShareDisplay(0x6267, 1));
    assert(!appleShareDisplay(0x6161706c, 1));
    assert(!appleShareDisplay(0x6267, 0x1234));
    sleepAndWake();
    selectPrimary();
    followPrimary();
    staleInput();
}
