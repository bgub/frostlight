#pragma once
#include <stdbool.h>
#include <stdint.h>

// ScreenCaptureKit supplies premultiplied BGRA. Extend only the contiguous
// translucent run at an edge, stopping before any opaque app content.
static inline void fillCorner(uint32_t *edge, int step, int limit) {
    int n = 0;
    while (n < limit && (edge[n * step] >> 24) != 255)
        n++;
    if (n == limit)
        return;
    for (int i = 0; i < n; i++)
        edge[i * step] = edge[n * step];
}

static inline void squareCorners(uint8_t *pixels, int stride, int width, int height) {
    // At 2x the outermost row of a macOS window can have 48 masked pixels.
    int limit = width / 2 < 64 ? width / 2 : 64;
    for (int y = 0; y < 64 && y < height / 2; y++) {
        uint32_t *top = (uint32_t *)(pixels + y * stride);
        uint32_t *bottom = (uint32_t *)(pixels + (height - 1 - y) * stride);
        fillCorner(top, 1, limit);
        fillCorner(top + width - 1, -1, limit);
        fillCorner(bottom, 1, limit);
        fillCorner(bottom + width - 1, -1, limit);
    }
}
