#pragma once
#import "Bridge.h"
#import "../protocol.h"
#import <Cocoa/Cocoa.h>
#import <CoreMedia/CoreMedia.h>

// Only streaming processes use the session socket. Queries have independent replies.
void sendGreeting(int width, int height, bool allowed, CGSize points);
void installReopenHandler(void);
void startReader(CGDirectDisplayID screen, bool allowed);
CGDirectDisplayID onlineMainDisplay(void);
void sendPacket(NSData *packet);
void sendRecord(uint32_t kind, const void *bytes, size_t length);
_Noreturn void fail(NSString *message);
void watchCursor(BOOL benchmark, CGDirectDisplayID screen);
bool prepareAudio(void);
void captureAudio(CMSampleBufferRef sample);
void startVideo(CGDirectDisplayID screen, int width, int height, int mbps, BOOL showCursor, BOOL audio);
void resizeCapture(int width, int height);

@class SCWindow, SCContentFilter;
void updateGroup(SCContentFilter *filter, CGRect source);
void startWindow(SCWindow *target, int rate, bool allowed, bool privateMode);
void startWindowVideo(SCWindow *target, int width, int height, int rate, bool showCursor);
void trackWindow(void);
bool resizeWindow(int w, int h);
CGRect inputBounds(CGDirectDisplayID display);
bool deliverInput(CGEventRef event, uint8_t kind, bool down);

void privacyStop(void);
void requireOrdinaryLease(void);
void reservePrivacy(void);
void protectWindowSession(void);
bool privacySessionLocked(void);
bool privacyPreflight(CGRect *virtualVisibleArea, NSString **error);
bool privacyWindowOnVirtual(CGRect windowRect);
bool privacyActivate(CGDirectDisplayID requiredTargetID, CGDirectDisplayID sessionVirtualID,
                     NSString *__autoreleasing *error);
bool privacyInputAllowed(uint8_t kind, int down);
CGEventSourceRef privacyEventSource(void);
void privacyTagEvent(CGEventRef event);
_Noreturn void frostlightExit(int code);
_Noreturn void frostlightWindowClosedExit(void);
