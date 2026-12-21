#pragma once
#import "Bridge.h"
#import "../../frostlight-proto/protocol.h"
#import <Cocoa/Cocoa.h>
#import <CoreMedia/CoreMedia.h>

// Only streaming processes use the session socket. Queries have independent replies.
void sendGreeting(int width, int height, bool allowed, CGSize points);
void startReader(CGDirectDisplayID screen, bool allowed);
CGDirectDisplayID onlineMainDisplay(void);
CGDirectDisplayID createWindowStage(int pixelW, int pixelH);
NSScreen *screenForDisplay(CGDirectDisplayID displayID);
NSString *cleanTextField(NSString *value);
void sendPacket(NSData *packet);
_Noreturn void fail(NSString *message);
void watchCursor(BOOL benchmark, CGDirectDisplayID screen);
bool prepareAudio(void);
void captureAudio(CMSampleBufferRef sample);
void startVideo(CGDirectDisplayID screen, int width, int height, int mbps, BOOL showCursor, BOOL audio);
void resizeCapture(int width, int height);

@class SCWindow, SCContentFilter;
void updateGroup(SCContentFilter *filter, CGRect source);
void startWindow(SCWindow *target, int rate, bool allowed);
void startWindowVideo(SCWindow *target, int width, int height, int rate, bool showCursor);
void trackWindow(void);
bool resizeWindow(int w, int h);
CGRect inputBounds(CGDirectDisplayID display);
bool deliverInput(CGEventRef event, uint8_t kind, bool down);
bool sessionLocked(void);
