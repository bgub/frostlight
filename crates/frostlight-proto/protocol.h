#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// Both ends run on little-endian machines, but binary fields are network order.
enum { MAX_DIMENSION = 4096, MAX_CURSOR = 128, MAX_PACKET = 32000000 };

enum { AUDIO_RATE = 48000, AUDIO_FRAMES = 960, MAX_OPUS = 1275 };

enum { SHIFT = 1, CONTROL = 2, OPTION = 4, COMMAND = 8 };

#define FROST_TAG(a, b, c, d)                                                                      \
    (((uint32_t)(uint8_t)(a) << 24) | ((uint32_t)(uint8_t)(b) << 16) |                             \
     ((uint32_t)(uint8_t)(c) << 8) | (uint32_t)(uint8_t)(d))

enum {
    RECORD_CURSOR = FROST_TAG('C', 'U', 'R', '2'),
    RECORD_END = FROST_TAG('E', 'N', 'D', '2'),
    RECORD_NAK = FROST_TAG('N', 'A', 'K', '2'),
    RECORD_BLOCKED = FROST_TAG('b', 'l', 'k', '2'),
    RECORD_CHILD_WINDOW = FROST_TAG('w', 'i', 'n', '2'),
};
