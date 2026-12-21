#import "UnlockSession.h"

#import <Cocoa/Cocoa.h>
#import <IOKit/IOKitLib.h>
#import <SystemConfiguration/SystemConfiguration.h>
#include <pwd.h>
#include <stdio.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

typedef struct {
    BOOL console;
    uint64_t sessionID;
    BOOL foreground;
    BOOL lockConfirmed;
    BOOL lockFlagPresent;
    BOOL secureLogin;
    NSString *user;
    NSNumber * _Nullable locked;
} FrostlightConsoleState;

static BOOL devConsoleOwnedBy(uid_t uid) {
    struct stat st;
    if (stat("/dev/console", &st) != 0) {
        return NO;
    }
    return S_ISCHR(st.st_mode) && st.st_uid == uid;
}

static NSArray<NSDictionary *> * _Nullable copySessionInfo(void) {
    SCDynamicStoreRef store = SCDynamicStoreCreate(NULL, CFSTR("frostlight-unlock"), NULL, NULL);
    if (store == NULL) {
        return nil;
    }
    CFStringRef key = SCDynamicStoreKeyCreateConsoleUser(NULL);
    CFPropertyListRef value = NULL;
    if (key != NULL) {
        value = SCDynamicStoreCopyValue(store, key);
        CFRelease(key);
    }
    CFRelease(store);
    if (value == NULL) {
        return nil;
    }
    NSDictionary *dict = CFBridgingRelease(value);
    if (![dict isKindOfClass:[NSDictionary class]]) {
        return nil;
    }
    id info = dict[@"SessionInfo"];
    if (![info isKindOfClass:[NSArray class]]) {
        return nil;
    }
    return (NSArray<NSDictionary *> *)info;
}

static NSArray<NSDictionary *> * _Nullable copyIOConsoleUsers(void) {
    io_registry_entry_t root = IORegistryGetRootEntry(kIOMainPortDefault);
    if (root == IO_OBJECT_NULL) {
        return nil;
    }
    CFTypeRef prop = IORegistryEntryCreateCFProperty(root, CFSTR("IOConsoleUsers"), kCFAllocatorDefault, 0);
    IOObjectRelease(root);
    if (prop == NULL) {
        return nil;
    }
    id users = CFBridgingRelease(prop);
    if (![users isKindOfClass:[NSArray class]]) {
        return nil;
    }
    return (NSArray<NSDictionary *> *)users;
}

static FrostlightConsoleState readConsoleState(void) {
    FrostlightConsoleState st;
    st.console = NO;
    st.sessionID = 0;
    st.foreground = NO;
    st.lockConfirmed = NO;
    st.lockFlagPresent = NO;
    st.secureLogin = NO;
    st.user = @"";
    st.locked = nil;

    uid_t uid = geteuid();
    struct passwd *pw = getpwuid(uid);
    NSString *pwName = (pw != NULL && pw->pw_name != NULL)
        ? [NSString stringWithUTF8String:pw->pw_name]
        : @"";
    if (pwName != nil) {
        st.user = pwName;
    }

    CFDictionaryRef rawSession = CGSessionCopyCurrentDictionary();
    NSDictionary *session = rawSession != NULL ? CFBridgingRelease(rawSession) : nil;
    if (![session isKindOfClass:[NSDictionary class]]) {
        return st;
    }

    BOOL onConsole = NO;
    BOOL loginDone = NO;
    frostlightDictBoolValue(session, @"kCGSSessionOnConsoleKey", &onConsole);
    frostlightDictBoolValue(session, @"kCGSessionLoginDoneKey", &loginDone);

    id cgUserObj = session[@"kCGSSessionUserNameKey"];
    NSString *cgUser = [cgUserObj isKindOfClass:[NSString class]] ? (NSString *)cgUserObj : @"";

    uint64_t sid = frostlightDictSessionID(session);
    st.sessionID = sid;

    BOOL cgMatches = onConsole && loginDone && frostlightDictUIDMatches(session, uid) &&
                     pwName.length > 0 && [cgUser isEqualToString:pwName] && sid > 0;

    uid_t reportedUID = (uid_t)-1;
    CFStringRef reportedName = SCDynamicStoreCopyConsoleUser(NULL, &reportedUID, NULL);
    BOOL hasReportedUser = (reportedName != NULL);
    if (reportedName != NULL) {
        CFRelease(reportedName);
    }

    BOOL ownsSeat = NO;
    if (hasReportedUser && cgMatches) {
        if (reportedUID == uid) {
            ownsSeat = soleSeat(uid, pwName, sid, reportedUID, NO, cgMatches, nil, nil);
        } else {
            NSArray<NSDictionary *> *sessionInfo = copySessionInfo();
            NSArray<NSDictionary *> *ioUsers = copyIOConsoleUsers();
            ownsSeat = soleSeat(uid, pwName, sid, reportedUID, devConsoleOwnedBy(uid), cgMatches,
                                sessionInfo, ioUsers);
        }
    }
    st.console = ownsSeat;

    NSRunningApplication *front = [NSWorkspace sharedWorkspace].frontmostApplication;
    BOOL login = [front.bundleIdentifier isEqualToString:@"com.apple.loginwindow"];
    st.foreground = st.console && front != nil && !login && front.active;

    id lockFlag = session[@"CGSSessionScreenIsLocked"];
    id lockedTime = session[@"CGSSessionScreenLockedTime"];
    int64_t securePID = 0;
    id securePIDObj = session[@"kCGSSessionSecureInputPID"];
    if ([securePIDObj isKindOfClass:[NSNumber class]]) {
        securePID = [(NSNumber *)securePIDObj longLongValue];
    }

    st.lockFlagPresent = (lockFlag != nil);
    st.locked = lockValue(login, st.foreground, lockFlag, lockedTime, securePID);
    st.lockConfirmed = st.console && [st.locked isEqual:@YES];

    BOOL flagYes = [lockFlag isKindOfClass:[NSNumber class]] && [(NSNumber *)lockFlag isEqual:@YES];
    NSString *execPath = front.executableURL.path;
    st.secureLogin = login && st.console && flagYes && securePID > 0 &&
                     front.processIdentifier == (pid_t)securePID && front.active &&
                     [execPath hasPrefix:@"/System/Library/CoreServices/loginwindow.app/"];

    return st;
}

static size_t readOnlineDisplays(FrostlightDisplaySnapshot *outSnapshots,
                                 NSMutableArray<NSDictionary *> * _Nullable outJSON,
                                 size_t maxCount) {
    CGDirectDisplayID ids[32];
    uint32_t limit = maxCount < 32 ? (uint32_t)maxCount : 32;
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(limit, ids, &count) != kCGErrorSuccess) {
        return 0;
    }

    for (uint32_t i = 0; i < count; i++) {
        CGDirectDisplayID d = ids[i];
        BOOL isMain = CGDisplayIsMain(d) != 0;
        BOOL isActive = CGDisplayIsActive(d) != 0;
        BOOL isAsleep = CGDisplayIsAsleep(d) != 0;
        CGDirectDisplayID mirrorOf = CGDisplayMirrorsDisplay(d);
        uint64_t mirrorID = (mirrorOf == kCGNullDirectDisplay) ? 0 : (uint64_t)mirrorOf;

        if (outSnapshots != NULL) {
            outSnapshots[i].displayID = (uint64_t)d;
            outSnapshots[i].isMain = isMain;
            outSnapshots[i].isActive = isActive;
            outSnapshots[i].isAsleep = isAsleep;
            outSnapshots[i].mirrorOf = mirrorID;
        }

        if (outJSON != nil) {
            CGRect bounds = CGDisplayBounds(d);
            size_t pixelsW = CGDisplayPixelsWide(d);
            size_t pixelsH = CGDisplayPixelsHigh(d);
            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(d);
            if (mode != NULL) {
                pixelsW = CGDisplayModeGetPixelWidth(mode);
                pixelsH = CGDisplayModeGetPixelHeight(mode);
                CGDisplayModeRelease(mode);
            }
            [outJSON addObject:@{
                @"id": @((uint64_t)d),
                @"main": @(isMain),
                @"active": @(isActive),
                @"asleep": @(isAsleep),
                @"mirror_of": @(mirrorID),
                @"x": @((int64_t)llround(bounds.origin.x)),
                @"y": @((int64_t)llround(bounds.origin.y)),
                @"width": @((uint64_t)llround(bounds.size.width)),
                @"height": @((uint64_t)llround(bounds.size.height)),
                @"pixels_w": @((uint64_t)pixelsW),
                @"pixels_h": @((uint64_t)pixelsH),
            }];
        }
    }
    return (size_t)count;
}

static char probeEligibility(uint64_t expectedSessionID, uint64_t expectedDisplayID) {
    FrostlightConsoleState st = readConsoleState();
    if (!st.secureLogin || st.sessionID != expectedSessionID || expectedSessionID == 0) {
        return 'L';
    }
    FrostlightDisplaySnapshot displays[32];
    size_t count = readOnlineDisplays(displays, nil, 32);
    return mirrorReady(displays, count, expectedDisplayID);
}

static void writeMarker(char c) {
    fputc((unsigned char)c, stdout);
    fflush(stdout);
}

static uint64_t monotonicMs(void) {
    return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) / 1000000ULL;
}

int32_t frostlightUnlockConsole(void) {
    @autoreleasepool {
        FrostlightConsoleState st = readConsoleState();
        NSMutableArray<NSDictionary *> *displays = [NSMutableArray array];
        readOnlineDisplays(NULL, displays, 32);

        NSDictionary *payload = @{
            @"console": @(st.console),
            @"user": st.user ?: @"",
            @"session_id": @(st.sessionID),
            @"foreground": @(st.foreground),
            @"locked": st.locked != nil ? st.locked : [NSNull null],
            @"lock_confirmed": @(st.lockConfirmed),
            @"lock_flag_present": @(st.lockFlagPresent),
            @"secure_login": @(st.secureLogin),
            @"displays": displays,
        };

        NSError *error = nil;
        NSData *json = [NSJSONSerialization dataWithJSONObject:payload options:0 error:&error];
        if (json == nil) {
            return 1;
        }
        fwrite(json.bytes, 1, json.length, stdout);
        fputc('\n', stdout);
        fflush(stdout);
        return 0;
    }
}

int32_t frostlightUnlockFinish(uint64_t sessionID) {
    @autoreleasepool {
        FrostlightConsoleState st = readConsoleState();
        if (!sameLock(st.console, st.sessionID, st.lockConfirmed, sessionID)) {
            return 2;
        }

        if (!CGDisplayIsAsleep(CGMainDisplayID())) {
            NSTask *task = [[NSTask alloc] init];
            task.executableURL = [NSURL fileURLWithPath:@"/usr/bin/pmset"];
            task.arguments = @[@"displaysleepnow"];
            task.standardInput = [NSFileHandle fileHandleWithNullDevice];
            task.standardOutput = [NSFileHandle fileHandleWithNullDevice];
            task.standardError = [NSFileHandle fileHandleWithNullDevice];
            NSError *launchErr = nil;
            if (![task launchAndReturnError:&launchErr]) {
                return 2;
            }
            [task waitUntilExit];
        }

        for (int i = 0; i < 60; i++) {
            FrostlightConsoleState poll = readConsoleState();
            if (!sameLock(poll.console, poll.sessionID, poll.lockConfirmed, sessionID)) {
                return 2;
            }
            if (CGDisplayIsAsleep(CGMainDisplayID())) {
                return 0;
            }
            usleep(50 * 1000);
        }
        return 2;
    }
}

int32_t frostlightUnlockProbe(uint64_t sessionID, uint64_t displayID) {
    @autoreleasepool {
        char err = probeEligibility(sessionID, displayID);
        if (err != 0) {
            writeMarker(err);
            return 2;
        }

        CGEventFlags initialFlags =
            CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState);
        if (!frostlightShiftProbeInitialClean(initialFlags)) {
            writeMarker('M');
            return 2;
        }

        writeMarker('R');

        FrostlightShiftProbeState probe;
        frostlightShiftProbeInit(&probe);
        uint64_t startMs = monotonicMs();
        for (;;) {
            uint64_t elapsedMs = monotonicMs() - startMs;
            CGEventFlags flags =
                CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState);
            if (frostlightShiftProbeStep(&probe, flags, elapsedMs)) {
                break;
            }
            if ((probe.edges == 0 && elapsedMs >= 220) || elapsedMs >= 400) {
                break;
            }
            usleep(5 * 1000);
        }

        err = probeEligibility(sessionID, displayID);
        if (err != 0) {
            writeMarker(err);
            return 2;
        }

        writeMarker(frostlightShiftProbeResult(&probe));
        return 0;
    }
}
