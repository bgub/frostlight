#import "Host.h"
#import <SystemConfiguration/SystemConfiguration.h>

static void openSettings(NSString *pane) {
    NSString *url = [@"x-apple.systempreferences:" stringByAppendingString:pane];
    [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:url]];
}

@interface HostSetupController : NSObject <NSWindowDelegate>
@property(strong) NSWindow *window;
@end

@implementation HostSetupController
+ (void)screenSettings:(id)sender {
    (void)sender;
    if (!(frostlightStatus() & 1))
        CGRequestScreenCaptureAccess();
    openSettings(@"com.apple.preference.security?Privacy_ScreenCapture");
}

+ (void)controlSettings:(id)sender {
    (void)sender;
    if (!AXIsProcessTrusted())
        AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)
                                          @{(__bridge id)kAXTrustedCheckOptionPrompt : @YES});
    openSettings(@"com.apple.preference.security?Privacy_Accessibility");
}

+ (void)sharingSettings:(id)sender {
    (void)sender;
    openSettings(@"com.apple.Sharing-Settings.extension");
}

- (void)done:(id)sender {
    (void)sender;
    [self.window orderOut:nil];
    [NSApp stopModal];
}

- (void)windowWillClose:(NSNotification *)note {
    (void)note;
    [NSApp stopModal];
}

static NSTextField *wrappingLabel(NSString *text, CGFloat size, NSFontWeight weight, NSColor *color,
                                  CGFloat maxWidth) {
    NSTextField *label = [NSTextField wrappingLabelWithString:text];
    label.font = [NSFont systemFontOfSize:size weight:weight];
    label.textColor = color;
    label.preferredMaxLayoutWidth = maxWidth;
    label.translatesAutoresizingMaskIntoConstraints = NO;
    [label setContentCompressionResistancePriority:NSLayoutPriorityRequired
                                    forOrientation:NSLayoutConstraintOrientationVertical];
    return label;
}

static NSView *permissionRow(NSString *title, NSTextField *status, SEL action) {
    NSTextField *name = [NSTextField labelWithString:title];
    name.font = [NSFont systemFontOfSize:13 weight:NSFontWeightMedium];
    name.translatesAutoresizingMaskIntoConstraints = NO;

    status.font = [NSFont systemFontOfSize:13 weight:NSFontWeightRegular];
    status.alignment = NSTextAlignmentRight;
    status.translatesAutoresizingMaskIntoConstraints = NO;

    NSButton *button = [NSButton buttonWithTitle:@"Settings…"
                                          target:HostSetupController.class
                                          action:action];
    button.bezelStyle = NSBezelStyleRounded;
    button.translatesAutoresizingMaskIntoConstraints = NO;

    NSView *spacer = [NSView new];
    spacer.translatesAutoresizingMaskIntoConstraints = NO;
    [spacer setContentHuggingPriority:NSLayoutPriorityDefaultLow
                       forOrientation:NSLayoutConstraintOrientationHorizontal];

    NSStackView *row = [NSStackView stackViewWithViews:@[ name, spacer, status, button ]];
    row.orientation = NSUserInterfaceLayoutOrientationHorizontal;
    row.alignment = NSLayoutAttributeCenterY;
    row.spacing = 12;
    row.translatesAutoresizingMaskIntoConstraints = NO;
    [status.widthAnchor constraintGreaterThanOrEqualToConstant:72].active = YES;
    return row;
}

+ (void)show {
    const CGFloat contentWidth = 440;
    HostSetupController *controller = [HostSetupController new];

    NSWindow *window = [[NSWindow alloc]
        initWithContentRect:NSMakeRect(0, 0, contentWidth + 40, 340)
                  styleMask:(NSWindowStyleMaskTitled | NSWindowStyleMaskClosable)
                    backing:NSBackingStoreBuffered
                      defer:NO];
    window.title = @"Set up frostlight Host";
    window.releasedWhenClosed = NO;
    window.delegate = controller;
    controller.window = window;

    NSTextField *heading =
        wrappingLabel(@"Set up frostlight Host", 15, NSFontWeightSemibold, NSColor.labelColor,
                      contentWidth);
    NSTextField *intro = wrappingLabel(
        @"Allow Screen Recording to share this Mac. For keyboard and mouse control, also allow "
         "Accessibility. Reopen frostlight after changing permissions.",
        13, NSFontWeightRegular, NSColor.secondaryLabelColor, contentWidth);

    NSTextField *capture = [NSTextField labelWithString:@""];
    NSTextField *control = [NSTextField labelWithString:@""];
    void (^refresh)(void) = ^{
        unsigned status = frostlightStatus();
        BOOL hasCapture = (status & 1) != 0;
        BOOL hasControl = (status & 6) == 6;
        capture.stringValue = hasCapture ? @"Allowed" : @"Required";
        capture.textColor = hasCapture ? NSColor.systemGreenColor : NSColor.systemOrangeColor;
        control.stringValue = hasControl ? @"Allowed" : @"View only";
        control.textColor = hasControl ? NSColor.systemGreenColor : NSColor.secondaryLabelColor;
    };
    refresh();

    NSView *captureRow = permissionRow(@"Screen Recording", capture, @selector(screenSettings:));
    NSView *controlRow = permissionRow(@"Accessibility", control, @selector(controlSettings:));

    NSBox *divider = [NSBox new];
    divider.boxType = NSBoxSeparator;
    divider.translatesAutoresizingMaskIntoConstraints = NO;

    NSTextField *steps = wrappingLabel(
        @"In System Settings → General → Sharing, turn on Remote Login for your account and keep "
         "this Mac logged in. From Linux or another Mac, connect over SSH to:",
        13, NSFontWeightRegular, NSColor.labelColor, contentWidth);

    NSString *local = CFBridgingRelease(SCDynamicStoreCopyLocalHostName(NULL));
    NSString *host =
        local.length ? [local stringByAppendingString:@".local"] : NSProcessInfo.processInfo.hostName;
    NSTextField *address =
        [NSTextField labelWithString:[NSString stringWithFormat:@"%@@%@", NSUserName(), host]];
    address.selectable = YES;
    address.font = [NSFont monospacedSystemFontOfSize:13 weight:NSFontWeightMedium];
    address.lineBreakMode = NSLineBreakByTruncatingMiddle;
    address.translatesAutoresizingMaskIntoConstraints = NO;

    NSTextField *hint = wrappingLabel(
        @"Outside this network, use a reachable hostname or VPN address in place of the .local "
         "name. You can close setup while connected.",
        12, NSFontWeightRegular, NSColor.secondaryLabelColor, contentWidth);

    NSButton *sharing = [NSButton buttonWithTitle:@"Open Sharing Settings…"
                                           target:self
                                           action:@selector(sharingSettings:)];
    sharing.bezelStyle = NSBezelStyleRounded;
    sharing.translatesAutoresizingMaskIntoConstraints = NO;

    NSButton *done = [NSButton buttonWithTitle:@"Done"
                                        target:controller
                                        action:@selector(done:)];
    done.bezelStyle = NSBezelStyleRounded;
    done.keyEquivalent = @"\r";
    done.translatesAutoresizingMaskIntoConstraints = NO;

    NSView *buttonSpacer = [NSView new];
    buttonSpacer.translatesAutoresizingMaskIntoConstraints = NO;
    [buttonSpacer setContentHuggingPriority:NSLayoutPriorityDefaultLow
                             forOrientation:NSLayoutConstraintOrientationHorizontal];

    NSStackView *buttons = [NSStackView stackViewWithViews:@[ sharing, buttonSpacer, done ]];
    buttons.orientation = NSUserInterfaceLayoutOrientationHorizontal;
    buttons.alignment = NSLayoutAttributeCenterY;
    buttons.translatesAutoresizingMaskIntoConstraints = NO;

    NSStackView *stack = [NSStackView stackViewWithViews:@[
        heading, intro, captureRow, controlRow, divider, steps, address, hint, buttons
    ]];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.alignment = NSLayoutAttributeLeading;
    stack.spacing = 12;
    stack.edgeInsets = NSEdgeInsetsMake(20, 20, 20, 20);
    stack.translatesAutoresizingMaskIntoConstraints = NO;
    [stack setCustomSpacing:6 afterView:heading];
    [stack setCustomSpacing:16 afterView:intro];
    [stack setCustomSpacing:16 afterView:controlRow];
    [stack setCustomSpacing:16 afterView:divider];
    [stack setCustomSpacing:8 afterView:steps];
    [stack setCustomSpacing:8 afterView:address];
    [stack setCustomSpacing:18 afterView:hint];

    NSView *root = window.contentView;
    [root addSubview:stack];
    [NSLayoutConstraint activateConstraints:@[
        [stack.topAnchor constraintEqualToAnchor:root.topAnchor],
        [stack.bottomAnchor constraintEqualToAnchor:root.bottomAnchor],
        [stack.leadingAnchor constraintEqualToAnchor:root.leadingAnchor],
        [stack.trailingAnchor constraintEqualToAnchor:root.trailingAnchor],
        [stack.widthAnchor constraintEqualToConstant:contentWidth + 40],
        [captureRow.widthAnchor constraintEqualToConstant:contentWidth],
        [controlRow.widthAnchor constraintEqualToConstant:contentWidth],
        [divider.widthAnchor constraintEqualToConstant:contentWidth],
        [address.widthAnchor constraintEqualToConstant:contentWidth],
        [buttons.widthAnchor constraintEqualToConstant:contentWidth],
    ]];

    [window layoutIfNeeded];
    [window setContentSize:stack.fittingSize];
    [window center];

    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    id observer = [center addObserverForName:NSApplicationDidBecomeActiveNotification
                                      object:NSApp
                                       queue:nil
                                  usingBlock:^(NSNotification *note __unused) {
                                      refresh();
                                  }];
    NSTimer *timer = [NSTimer scheduledTimerWithTimeInterval:1.0
                                                     repeats:YES
                                                       block:^(NSTimer *t __unused) {
                                                           refresh();
                                                       }];

    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    [NSApp activate];
    [window makeKeyAndOrderFront:nil];
    [NSApp runModalForWindow:window];

    [timer invalidate];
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
