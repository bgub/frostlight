#import "../crates/frostlight-mac/mac/UnlockSession.h"

#include <assert.h>
#include <stdio.h>

static void testSoleSeat(void) {
    // Normal case: reported UID matches current UID and CGSession matches.
    assert(soleSeat(501, @"alice", 100008, 501, NO, YES, nil, nil));
    assert(!soleSeat(501, @"alice", 100008, 501, YES, NO, nil, nil));
    assert(!soleSeat(501, @"alice", 0, 501, YES, YES, nil, nil));
    assert(!soleSeat(501, @"", 100008, 501, YES, YES, nil, nil));

    // Valid stale disconnected secondary console seat.
    NSArray<NSDictionary *> *validSessionInfo = @[
        @{
            @"kCGSSessionUserIDKey": @(502),
            @"kCGSSessionUserNameKey": @"bob",
            @"kCGSSessionOnConsoleKey": @NO,
            @"kCGSessionLoginDoneKey": @YES,
            @"kCGSSessionAuditIDKey": @(100001),
        },
        @{
            @"kCGSSessionUserIDKey": @(501),
            @"kCGSSessionUserNameKey": @"alice",
            @"kCGSSessionOnConsoleKey": @YES,
            @"kCGSessionLoginDoneKey": @YES,
            @"kCGSSessionAuditIDKey": @(100008),
        },
    ];
    NSArray<NSDictionary *> *validIOUsers = @[
        @{
            @"kCGSSessionUserIDKey": @(501),
            @"kCGSSessionUserNameKey": @"alice",
            @"kCGSSessionOnConsoleKey": @YES,
            @"kCGSessionLoginDoneKey": @YES,
            @"kCGSSessionAuditIDKey": @(100008),
        },
    ];

    assert(soleSeat(501, @"alice", 100008, 502, YES, YES, validSessionInfo, validIOUsers));

    // Reject if stale UID < 500 (e.g. root / loginwindow).
    assert(!soleSeat(501, @"alice", 100008, 0, YES, YES, validSessionInfo, validIOUsers));
    assert(!soleSeat(501, @"alice", 100008, 499, YES, YES, validSessionInfo, validIOUsers));

    // Reject if /dev/console not owned by current user.
    assert(!soleSeat(501, @"alice", 100008, 502, NO, YES, validSessionInfo, validIOUsers));

    // Reject if stale seat is still on-console.
    NSArray<NSDictionary *> *staleOnConsole = @[
        @{
            @"kCGSSessionUserIDKey": @(502),
            @"kCGSSessionUserNameKey": @"bob",
            @"kCGSSessionOnConsoleKey": @YES,
        },
        validSessionInfo[1],
    ];
    assert(!soleSeat(501, @"alice", 100008, 502, YES, YES, staleOnConsole, validIOUsers));

    // Reject if SessionInfo does not have exactly 2 rows.
    assert(!soleSeat(501, @"alice", 100008, 502, YES, YES, @[validSessionInfo[1]], validIOUsers));

    // Reject if IOConsoleUsers has != 1 row or LoginDone is false.
    NSArray<NSDictionary *> *twoIOUsers = @[validIOUsers[0], validIOUsers[0]];
    assert(!soleSeat(501, @"alice", 100008, 502, YES, YES, validSessionInfo, twoIOUsers));

    NSArray<NSDictionary *> *ioNotLoggedIn = @[
        @{
            @"kCGSSessionUserIDKey": @(501),
            @"kCGSSessionUserNameKey": @"alice",
            @"kCGSSessionOnConsoleKey": @YES,
            @"kCGSessionLoginDoneKey": @NO,
            @"kCGSSessionAuditIDKey": @(100008),
        },
    ];
    assert(!soleSeat(501, @"alice", 100008, 502, YES, YES, validSessionInfo, ioNotLoggedIn));

    // Reject if session ID mismatches.
    assert(!soleSeat(501, @"alice", 999999, 502, YES, YES, validSessionInfo, validIOUsers));
}

static void testLockValue(void) {
    // Locked when loginwindow is frontmost or lock flag is @YES.
    assert([lockValue(YES, NO, nil, nil, 0) isEqual:@YES]);
    assert([lockValue(NO, YES, @YES, nil, 0) isEqual:@YES]);
    assert([lockValue(NO, NO, @YES, @(12345), 99) isEqual:@YES]);

    // Unlocked only when foreground, no lockedTime, no securePID, and flag absent or @NO.
    assert([lockValue(NO, YES, nil, nil, 0) isEqual:@NO]);
    assert([lockValue(NO, YES, @NO, nil, 0) isEqual:@NO]);

    // Indeterminate (nil) cases.
    assert(lockValue(NO, NO, nil, nil, 0) == nil);
    assert(lockValue(NO, NO, @NO, nil, 0) == nil);
    assert(lockValue(NO, YES, @NO, @(1700000000), 0) == nil);
    assert(lockValue(NO, YES, @NO, nil, 4242) == nil);
    assert(lockValue(NO, YES, @"unexpected", nil, 0) == nil);
    assert(lockValue(NO, YES, @(2), nil, 0) == nil);
}

static void testMirrorReady(void) {
    FrostlightDisplaySnapshot ready = {
        .displayID = 2,
        .isMain = YES,
        .isActive = YES,
        .isAsleep = NO,
        .mirrorOf = 0,
    };
    assert(mirrorReady(&ready, 1, 2) == 0);

    // Wrong count or ID or non-main -> 'D'.
    assert(mirrorReady(&ready, 0, 2) == 'D');
    assert(mirrorReady(&ready, 1, 3) == 'D');
    assert(mirrorReady(&ready, 1, 0) == 'D');
    FrostlightDisplaySnapshot two[2] = {ready, ready};
    assert(mirrorReady(two, 2, 2) == 'D');

    FrostlightDisplaySnapshot notMain = ready;
    notMain.isMain = NO;
    assert(mirrorReady(&notMain, 1, 2) == 'D');

    // Inactive, asleep, or mirrored -> 'I'.
    FrostlightDisplaySnapshot inactive = ready;
    inactive.isActive = NO;
    assert(mirrorReady(&inactive, 1, 2) == 'I');

    FrostlightDisplaySnapshot asleep = ready;
    asleep.isAsleep = YES;
    assert(mirrorReady(&asleep, 1, 2) == 'I');

    FrostlightDisplaySnapshot mirrored = ready;
    mirrored.mirrorOf = 1;
    assert(mirrorReady(&mirrored, 1, 2) == 'I');
}

static void testSameLock(void) {
    assert(sameLock(YES, 100008, YES, 100008));
    assert(!sameLock(NO, 100008, YES, 100008));
    assert(!sameLock(YES, 100008, NO, 100008));
    assert(!sameLock(YES, 100008, YES, 100009));
    assert(!sameLock(YES, 0, YES, 0));
}

static void testShiftProbeStateMachine(void) {
    // Initial modifier checks.
    assert(frostlightShiftProbeInitialClean(0));
    assert(!frostlightShiftProbeInitialClean(kCGEventFlagMaskShift));
    assert(!frostlightShiftProbeInitialClean(kCGEventFlagMaskControl));
    assert(!frostlightShiftProbeInitialClean(kCGEventFlagMaskAlternate));
    assert(!frostlightShiftProbeInitialClean(kCGEventFlagMaskCommand));
    assert(!frostlightShiftProbeInitialClean(kCGEventFlagMaskAlphaShift));

    // Clean 2-edge Shift pulse + 40 ms quiet window -> 'Y'.
    FrostlightShiftProbeState st;
    frostlightShiftProbeInit(&st);
    assert(!frostlightShiftProbeStep(&st, 0, 0));
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 10));
    assert(st.edges == 1 && st.shiftDown);
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 90));
    assert(!frostlightShiftProbeStep(&st, 0, 100));
    assert(st.edges == 2 && !st.shiftDown && st.quietStarted);
    assert(!frostlightShiftProbeStep(&st, 0, 135));
    assert(frostlightShiftProbeStep(&st, 0, 140));
    assert(frostlightShiftProbeResult(&st) == 'Y');

    // No Shift edges -> 'N'.
    frostlightShiftProbeInit(&st);
    for (uint64_t t = 0; t <= 400; t += 5) {
        assert(!frostlightShiftProbeStep(&st, 0, t));
    }
    assert(frostlightShiftProbeResult(&st) == 'N');

    // Stuck Shift (only 1 edge) -> 'X'.
    frostlightShiftProbeInit(&st);
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 10));
    assert(frostlightShiftProbeResult(&st) == 'X');

    // Extra Shift edge during quiet window (> 2 edges) -> 'X'.
    frostlightShiftProbeInit(&st);
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 10));
    assert(!frostlightShiftProbeStep(&st, 0, 100));
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 115));
    assert(!frostlightShiftProbeStep(&st, 0, 125));
    assert(frostlightShiftProbeStep(&st, 0, 140));
    assert(st.edges == 4);
    assert(frostlightShiftProbeResult(&st) == 'X');

    // Interference from Command during pulse -> 'X'.
    frostlightShiftProbeInit(&st);
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift, 10));
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskShift | kCGEventFlagMaskCommand, 50));
    assert(!frostlightShiftProbeStep(&st, 0, 100));
    assert(frostlightShiftProbeStep(&st, 0, 140));
    assert(st.interference);
    assert(frostlightShiftProbeResult(&st) == 'X');

    // Interference without Shift -> 'X'.
    frostlightShiftProbeInit(&st);
    assert(!frostlightShiftProbeStep(&st, kCGEventFlagMaskControl, 20));
    assert(frostlightShiftProbeResult(&st) == 'X');
}

int main(void) {
    @autoreleasepool {
        testSoleSeat();
        testLockValue();
        testMirrorReady();
        testSameLock();
        testShiftProbeStateMachine();
        printf("unlock.m unit tests passed\n");
    }
    return 0;
}
