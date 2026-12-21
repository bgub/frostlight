#import <Cocoa/Cocoa.h>
#include <assert.h>

@interface NSAlert (SetupTest)
- (NSModalResponse)checkLayout;
@end

// Lay out the real setup alert without showing it.
#define runModal checkLayout
#import "../crates/frostlight-mac/mac/Setup.m"
#undef runModal

static int controls;

uint32_t frostlightStatus(void) { return 0; }

static void checkClear(NSView *view, NSView *accessory) {
    if (view.hidden || view == accessory)
        return;
    if ([view isKindOfClass:NSTextField.class] || [view isKindOfClass:NSButton.class]) {
        controls++;
        NSRect frame = NSInsetRect([accessory convertRect:view.bounds fromView:view], 1, 1);
        assert(!NSIntersectsRect(frame, accessory.bounds));
    }
    for (NSView *child in view.subviews)
        checkClear(child, accessory);
}

@implementation NSAlert (SetupTest)

- (NSModalResponse)checkLayout {
    [self layout];
    [self.window.contentView layoutSubtreeIfNeeded];
    checkClear(self.window.contentView, self.accessoryView);
    return NSModalResponseOK;
}

@end

int main(void) {
    frostlightSetup();
    // The alert's title, description and Done button.
    assert(controls >= 3);
}
