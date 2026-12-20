#import "Host.h"
#import <SystemConfiguration/SystemConfiguration.h>

static void openSettings(NSString *pane) {
    NSString *url = [@"x-apple.systempreferences:" stringByAppendingString:pane];
    [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:url]];
}

@interface HostSetupController : NSObject
@end

@implementation HostSetupController
+ (void)screenSettings:(id)sender {
    if (!(frostlightStatus() & 1))
        CGRequestScreenCaptureAccess();
    openSettings(@"com.apple.preference.security?Privacy_ScreenCapture");
}

+ (void)controlSettings:(id)sender {
    if (!AXIsProcessTrusted())
        AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)
                                          @{(__bridge id)kAXTrustedCheckOptionPrompt : @YES});
    openSettings(@"com.apple.preference.security?Privacy_Accessibility");
}

+ (void)sharingSettings:(id)sender {
    openSettings(@"com.apple.Sharing-Settings.extension");
}

+ (void)show {
    NSAlert *alert = [NSAlert new];
    alert.messageText = @"Set up frostlight Host";
    alert.informativeText = @"Allow screen recording to share this Mac. For keyboard and mouse control, "
                             "also allow Accessibility. Reopen frostlight after changing permissions.";
    [alert addButtonWithTitle:@"Done"];

    NSTextField *capture = [NSTextField labelWithString:@""];
    NSTextField *control = [NSTextField labelWithString:@""];
    void (^refresh)(NSNotification *) = ^(NSNotification *note __unused) {
        unsigned status = frostlightStatus();
        capture.stringValue = (status & 1) ? @"Allowed" : @"Required";
        control.stringValue = (status & 6) == 6 ? @"Allowed" : @"View only";
    };
    refresh(nil);
    NSGridView *permissions = [NSGridView gridViewWithViews:@[
        @[
            [NSTextField labelWithString:@"Screen Recording"], capture,
            [NSButton buttonWithTitle:@"Settings…" target:self action:@selector(screenSettings:)]
        ],
        @[
            [NSTextField labelWithString:@"Accessibility"], control,
            [NSButton buttonWithTitle:@"Settings…" target:self action:@selector(controlSettings:)]
        ]
    ]];
    permissions.rowAlignment = NSGridRowAlignmentFirstBaseline;
    permissions.columnSpacing = 18;

    NSString *local = CFBridgingRelease(SCDynamicStoreCopyLocalHostName(NULL));
    NSString *host = local.length ? [local stringByAppendingString:@".local"] : NSProcessInfo.processInfo.hostName;
    NSTextField *address = [NSTextField labelWithString:[NSString stringWithFormat:@"%@@%@", NSUserName(), host]];
    address.selectable = YES;
    address.font = [NSFont monospacedSystemFontOfSize:13 weight:NSFontWeightMedium];
    address.lineBreakMode = NSLineBreakByTruncatingMiddle;

    NSTextField *steps = [NSTextField wrappingLabelWithString:
        @"In General → Sharing, turn on Remote Login and allow your account. Keep this Mac logged in. "
         "From Linux, set up SSH key access to the address below, then add the Mac in frostlight → Machines."];
    NSTextField *hint = [NSTextField wrappingLabelWithString:
        @"Outside this network, use a reachable hostname or VPN address in place of the .local name. "
         "You can close setup while connected."];
    hint.textColor = NSColor.secondaryLabelColor;
    NSButton *sharing = [NSButton buttonWithTitle:@"Open Sharing Settings…" target:self
                                          action:@selector(sharingSettings:)];
    NSStackView *stack = [NSStackView stackViewWithViews:@[ permissions, steps, sharing, address, hint ]];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.alignment = NSLayoutAttributeLeading;
    stack.spacing = 12;
    [stack.widthAnchor constraintEqualToConstant:380].active = YES;
    for (NSView *view in @[ steps, address, hint ])
        [view.widthAnchor constraintEqualToAnchor:stack.widthAnchor].active = YES;
    // Wrapping labels report their full height only after layout.
    [stack layoutSubtreeIfNeeded];
    stack.frame = (NSRect){NSZeroPoint, stack.fittingSize};
    alert.accessoryView = stack;

    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    id observer = [center addObserverForName:NSApplicationDidBecomeActiveNotification
                                      object:NSApp queue:nil usingBlock:refresh];
    [NSApp activate];
    [alert runModal];
    [center removeObserver:observer];
}
@end

// Background workers (query host, stream workers, persistent desktop) run with
// LSUIElement=true and no window. When the user double-clicks frostlight.app in
// Finder while one of them is alive, macOS delivers a reopen event instead of
// starting a new process; spawn a fresh setup instance so setup always opens.
@interface FrostlightReopenDelegate : NSObject <NSApplicationDelegate>
@end

@implementation FrostlightReopenDelegate
- (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)flag {
    (void)sender;
    (void)flag;
    NSString *bundle = NSBundle.mainBundle.bundlePath;
    if (bundle.length) {
        NSTask *task = [NSTask new];
        task.executableURL = [NSURL fileURLWithPath:@"/usr/bin/open"];
        task.arguments = @[ @"-n", bundle ];
        [task launchAndReturnError:nil];
    }
    return NO;
}
@end

static FrostlightReopenDelegate *reopenDelegate;

void installReopenHandler(void) {
    reopenDelegate = [FrostlightReopenDelegate new];
    NSApp.delegate = reopenDelegate;
}

void frostlightSetup(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [HostSetupController show];
    }
}
