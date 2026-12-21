#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Mac-side read-only console status, lock-finish, and Shift-readiness probe
// entrypoints for Frostlight remote unlock.
int32_t frostlightUnlockConsole(void);
int32_t frostlightUnlockFinish(uint64_t sessionID);
int32_t frostlightUnlockProbe(uint64_t sessionID, uint64_t displayID);

#ifdef __OBJC__
#include <CoreGraphics/CoreGraphics.h>
#include <Foundation/Foundation.h>
#include <sys/types.h>

NS_ASSUME_NONNULL_BEGIN

// Pure testable helpers shared by Unlock.m and tests/unlock.m.

typedef struct {
    uint64_t displayID;
    BOOL isMain;
    BOOL isActive;
    BOOL isAsleep;
    uint64_t mirrorOf;
} FrostlightDisplaySnapshot;

static inline uint64_t frostlightDictSessionID(NSDictionary *dict) {
    for (NSString *key in @[ @"kCGSSessionAuditIDKey", @"kSCSecuritySessionID" ]) {
        id val = dict[key];
        if ([val isKindOfClass:[NSNumber class]]) {
            long long n = [(NSNumber *)val longLongValue];
            if (n > 0) {
                return (uint64_t)n;
            }
        }
    }
    return 0;
}

static inline BOOL frostlightDictUIDMatches(NSDictionary *dict, uid_t expected) {
    id val = dict[@"kCGSSessionUserIDKey"];
    if (![val isKindOfClass:[NSNumber class]]) {
        return NO;
    }
    int64_t n = [(NSNumber *)val longLongValue];
    return n >= 0 && (uint64_t)n == (uint64_t)expected;
}

static inline BOOL frostlightDictBoolValue(NSDictionary *dict, NSString *key, BOOL *outValue) {
    id val = dict[key];
    if (![val isKindOfClass:[NSNumber class]]) {
        return NO;
    }
    *outValue = [(NSNumber *)val boolValue];
    return YES;
}

// Validates console seat ownership, including the macOS stale disconnected
// secondary console seat case where SCDynamicStoreCopyConsoleUser still
// reports a stale UID (>= 500) while /dev/console, CGSession, SessionInfo,
// and IOConsoleUsers all prove the current user holds the sole active seat.
static inline BOOL soleSeat(uid_t currentUID,
                            NSString *currentUser,
                            uint64_t currentSID,
                            uid_t reportedUID,
                            BOOL devConsoleOwned,
                            BOOL cgMatches,
                            NSArray<NSDictionary *> * _Nullable sessionInfo,
                            NSArray<NSDictionary *> * _Nullable ioConsoleUsers) {
    if (!cgMatches || currentSID == 0 || currentUser.length == 0) {
        return NO;
    }
    if (reportedUID == currentUID) {
        return YES;
    }
    if (reportedUID < 500 || !devConsoleOwned) {
        return NO;
    }
    if (![sessionInfo isKindOfClass:[NSArray class]] || sessionInfo.count != 2) {
        return NO;
    }
    if (![ioConsoleUsers isKindOfClass:[NSArray class]] || ioConsoleUsers.count != 1) {
        return NO;
    }

    BOOL sawStale = NO;
    BOOL sawCurrent = NO;
    for (id item in sessionInfo) {
        if (![item isKindOfClass:[NSDictionary class]]) {
            return NO;
        }
        NSDictionary *row = (NSDictionary *)item;
        BOOL onConsole = NO;
        if (!frostlightDictBoolValue(row, @"kCGSSessionOnConsoleKey", &onConsole)) {
            return NO;
        }
        if (frostlightDictUIDMatches(row, reportedUID) && !onConsole) {
            if (sawStale) {
                return NO;
            }
            sawStale = YES;
        } else if (frostlightDictUIDMatches(row, currentUID) && onConsole) {
            if (sawCurrent) {
                return NO;
            }
            id rowUser = row[@"kCGSSessionUserNameKey"];
            if (![rowUser isKindOfClass:[NSString class]] ||
                ![(NSString *)rowUser isEqualToString:currentUser]) {
                return NO;
            }
            BOOL loginDone = NO;
            if (row[@"kCGSessionLoginDoneKey"] != nil &&
                (!frostlightDictBoolValue(row, @"kCGSessionLoginDoneKey", &loginDone) || !loginDone)) {
                return NO;
            }
            uint64_t rowSID = frostlightDictSessionID(row);
            if (rowSID != 0 && rowSID != currentSID) {
                return NO;
            }
            sawCurrent = YES;
        } else {
            return NO;
        }
    }
    if (!sawStale || !sawCurrent) {
        return NO;
    }

    id ioItem = ioConsoleUsers[0];
    if (![ioItem isKindOfClass:[NSDictionary class]]) {
        return NO;
    }
    NSDictionary *ioRow = (NSDictionary *)ioItem;
    if (!frostlightDictUIDMatches(ioRow, currentUID)) {
        return NO;
    }
    id ioUser = ioRow[@"kCGSSessionUserNameKey"];
    if (![ioUser isKindOfClass:[NSString class]] ||
        ![(NSString *)ioUser isEqualToString:currentUser]) {
        return NO;
    }
    BOOL ioOnConsole = NO;
    BOOL ioLoginDone = NO;
    if (!frostlightDictBoolValue(ioRow, @"kCGSSessionOnConsoleKey", &ioOnConsole) || !ioOnConsole) {
        return NO;
    }
    if (!frostlightDictBoolValue(ioRow, @"kCGSessionLoginDoneKey", &ioLoginDone) || !ioLoginDone) {
        return NO;
    }
    uint64_t ioSID = frostlightDictSessionID(ioRow);
    if (ioSID != 0 && ioSID != currentSID) {
        return NO;
    }
    return YES;
}

// Evaluates console lock state:
// - @YES when loginwindow is frontmost or CGSSessionScreenIsLocked == @YES
// - nil (indeterminate / JSON null) when !foreground, lockedTime is set,
//   securePID is non-zero, or lockFlag is neither absent nor @NO
// - @NO otherwise.
static inline NSNumber * _Nullable lockValue(BOOL login,
                                             BOOL foreground,
                                             id _Nullable lockFlag,
                                             id _Nullable lockedTime,
                                             int64_t securePID) {
    BOOL flagTrue = [lockFlag isKindOfClass:[NSNumber class]] && [(NSNumber *)lockFlag isEqual:@YES];
    if (login || flagTrue) {
        return @YES;
    }
    BOOL flagAbsentOrNo =
        (lockFlag == nil) ||
        ([lockFlag isKindOfClass:[NSNumber class]] && [(NSNumber *)lockFlag isEqual:@NO]);
    if (!foreground || lockedTime != nil || securePID != 0 || !flagAbsentOrNo) {
        return nil;
    }
    return @NO;
}

// Verifies the expected sole online display is ready for Shift-probe input.
// Returns 0 when ready, 'D' on display topology/ID mismatch, or 'I' when
// inactive, asleep, or mirroring another display.
static inline char mirrorReady(const FrostlightDisplaySnapshot * _Nullable displays,
                               size_t count,
                               uint64_t expectedDisplayID) {
    if (displays == NULL || count != 1 || expectedDisplayID == 0) {
        return 'D';
    }
    const FrostlightDisplaySnapshot *d = &displays[0];
    if (d->displayID != expectedDisplayID || !d->isMain) {
        return 'D';
    }
    if (!d->isActive || d->isAsleep || d->mirrorOf != 0) {
        return 'I';
    }
    return 0;
}

// Verifies a confirmed lock on the expected console session ID.
static inline BOOL sameLock(BOOL console,
                            uint64_t sessionID,
                            BOOL lockConfirmed,
                            uint64_t expectedSessionID) {
    return expectedSessionID > 0 && console && sessionID == expectedSessionID && lockConfirmed;
}

// Shift pulse edge and modifier interference observer state machine.
static const CGEventFlags kFrostlightOtherModifiersMask =
    kCGEventFlagMaskControl |
    kCGEventFlagMaskAlternate |
    kCGEventFlagMaskCommand |
    kCGEventFlagMaskAlphaShift;

typedef struct {
    BOOL shiftDown;
    uint32_t edges;
    BOOL interference;
    BOOL quietStarted;
    uint64_t quietStartMs;
} FrostlightShiftProbeState;

static inline void frostlightShiftProbeInit(FrostlightShiftProbeState *state) {
    state->shiftDown = NO;
    state->edges = 0;
    state->interference = NO;
    state->quietStarted = NO;
    state->quietStartMs = 0;
}

static inline BOOL frostlightShiftProbeInitialClean(CGEventFlags flags) {
    return (flags & (kCGEventFlagMaskShift | kFrostlightOtherModifiersMask)) == 0;
}

// Advances the Shift probe state machine with a modifier sample at nowMs.
// Returns YES once 40 ms of quiet time has elapsed after the 2nd Shift edge.
static inline BOOL frostlightShiftProbeStep(FrostlightShiftProbeState *state,
                                            CGEventFlags flags,
                                            uint64_t nowMs) {
    if ((flags & kFrostlightOtherModifiersMask) != 0) {
        state->interference = YES;
    }
    BOOL down = (flags & kCGEventFlagMaskShift) != 0;
    if (down != state->shiftDown) {
        state->shiftDown = down;
        state->edges += 1;
        if (state->edges == 2 && !state->quietStarted) {
            state->quietStarted = YES;
            state->quietStartMs = nowMs;
        }
    }
    return state->quietStarted && (nowMs >= state->quietStartMs) &&
           ((nowMs - state->quietStartMs) >= 40);
}

// Maps final Shift probe state to ASCII result marker:
// 'X' on interference, stuck Shift, or > 2 edges; 'Y' on clean 2-edge pulse;
// 'N' when no Shift edge was observed.
static inline char frostlightShiftProbeResult(const FrostlightShiftProbeState *state) {
    if (state->shiftDown || state->interference || state->edges > 2) {
        return 'X';
    }
    if (state->edges == 2) {
        return 'Y';
    }
    return 'N';
}

NS_ASSUME_NONNULL_END
#endif
