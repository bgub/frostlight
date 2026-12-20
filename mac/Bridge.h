#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Frostlight's in-process Rust/macOS ABI. No Objective-C objects, Rust values,
// exceptions or unwinding cross this boundary. All pointers are borrowed only
// for the call. Copy before dispatching asynchronous work. Strings are non-null,
// NUL-terminated UTF-8. Byte spans are read-only and may be null only at length
// zero. Use C bool (never AppKit BOOL), fixed-width IDs and size_t byte counts.

// Native entry points
// Process main thread. A stream worker owns one session. Its state must never
// be shared with the query host, persistent desktop owner or privacy helper.
void frostlightSetup(void);
bool frostlightDesktop(int32_t width, int32_t height);
void frostlightStart(bool mainDisplay, bool bench, int32_t width, int32_t height, int32_t bitrate,
                     bool audio, bool allowed, bool privateMode);
void frostlightMirror(const char *bundle, int32_t rate, bool allowed, bool privateMode);
void frostlightWindow(uint32_t window, int32_t pid, int32_t rate, bool allowed, bool privateMode);
void frostlightPatternAudio(void);
void frostlightPattern(int32_t width, int32_t height, int32_t rate);
_Noreturn void frostlightPrivacyHelper(void);
void frostlightRunQueries(void);

// Status can also be read on the serial query worker. Query waits for AppKit,
// so never call it on the main thread. Pass out unchanged to exactly one
// frostlightQueryReply on the calling thread before returning. Native code
// must never dereference, retain, free or send this Rust-owned token to a block.
uint32_t frostlightStatus(void);
bool testInput(void);
void frostlightQuery(const char *kind, uint32_t window, int32_t pid, void *out);

// The stream's serial input reader owns command ordering and held input.
// Native code marshals UI work to AppKit. muteAudio also sets startup mute.
bool frostlightControlsReady(void);
bool inputFocused(void);
void focusWindow(void);
void admitBlockedWindow(void);
void closeWindow(void);
void beginCopy(bool drag);
void exportDrag(void);
bool importClipboard(const uint8_t *data, size_t length);
bool postInput(uint32_t screen, uint8_t kind, int32_t a, int32_t b, int32_t c, int32_t modifiers);
// FROST2 pairs a validated FIFO ACK with the
// host's first-chunk send time and complete encoded access unit size.
void acknowledgeFrame(uint64_t ackUs, uint64_t decodeUs, uint64_t queuedUs, uint32_t bytes);
void muteAudio(bool mute);
void requestResize(int32_t width, int32_t height);
void frostlightPrivacyHeartbeat(void);
_Noreturn void frostlightDisconnectExit(void);

// The output worker checks readiness while writing. Never wait on the writer.
bool frostlightPrivacyReady(void);

// Rust callbacks
// Start one reader off the main thread. Screen zero denotes a window or
// pattern. Reconnect must wake the reader without waiting for a socket writer.
void frostlightRead(uint32_t screen, bool allowed);
void frostlightReconnect(void);

// The resize path advances the atomic generation. Capture snapshots it before
// asynchronous encoding and returns that same generation with the media.
void frostlightGeometryChanged(void);
uint64_t frostlightGeometry(void);

// AppKit, encoder and clipboard callbacks can send concurrently. Native owns
// bytes until return. Rust must finish reading or copy them before returning.
void frostlightSend(const uint8_t *bytes, size_t length);
void frostlightRecord(uint32_t kind, const uint8_t *bytes, size_t length);
void frostlightMedia(const uint8_t *bytes, size_t length, uint64_t timeUs, uint64_t geometry, bool audio);
void frostlightClipboard(const uint8_t *bytes, size_t length, bool drag);

// Only frostlightQuery's serial worker may use out. Rust exclusively owns
// the reply buffer and copies bytes synchronously, even for binary replies.
void frostlightQueryReply(void *out, const uint8_t *bytes, size_t length);
