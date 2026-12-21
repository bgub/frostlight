#include "../crates/frostlight-mac/mac/Corners.h"
#include <assert.h>

int main(void) {
    uint32_t frame[160][168] = {0};
    for (int y = 0; y < 160; y++)
        for (int x = 0; x < 160; x++)
            frame[y][x] = 0xff000000u | (y << 8) | x;

    frame[0][0] = frame[0][159] = frame[159][0] = frame[159][159] = 0;
    frame[0][1] = 0x80000000;
    frame[0][8] = frame[80][0] = 0;
    squareCorners((uint8_t *)frame, sizeof frame[0], 160, 160);
    assert(frame[0][0] == frame[0][2] && frame[0][1] == frame[0][2]);
    assert(frame[0][159] == frame[0][158]);
    assert(frame[159][0] == frame[159][1]);
    assert(frame[159][159] == frame[159][158]);
    assert(!frame[0][8] && !frame[80][0] && !frame[0][160]);
    uint32_t transparent[4][4] = {0};
    squareCorners((uint8_t *)transparent, sizeof transparent[0], 4, 4);
    assert(!transparent[0][0]);
}
