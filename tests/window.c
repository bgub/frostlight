#include "../mac/WindowGeometry.h"
#include <assert.h>

int main(void) {
    CGRect area = windowCoordinates(CGRectMake(0, 0, 1440, 902), 932);
    CGRect display = CGRectMake(0, 0, 1440, 932);
    CGRect stale = CGRectMake(0, -931, 1440, 932);
    assert(CGRectEqualToRect(windowWorkArea(display, stale, CGRectMake(0, -931, 1440, 902)), area));
    assert(CGRectEqualToRect(windowWorkArea(display, stale, CGRectZero), display));
    assert(CGRectEqualToRect(windowWorkArea(display, CGRectZero, stale), display));
    CGRect other = CGRectMake(-1440, -932, 1440, 932);
    assert(CGRectEqualToRect(windowWorkArea(other, display, CGRectMake(50, 20, 1390, 882)),
                             CGRectMake(-1390, -902, 1390, 882)));
    assert(CGSizeEqualToSize(fitWindow(CGSizeMake(705, 889), area), CGSizeMake(705, 889)));
    CGRect server = CGRectMake(15, 30, 1425, 889);
    CGRect ax = CGRectOffset(server, 0, 931);
    CGRect local = accessibilityArea(area, server, ax);
    assert(CGRectEqualToRect(accessibilityArea(area, server, server), area));
    assert(CGPointEqualToPoint(windowOrigin(ax.origin, CGSizeMake(705, 889), local), ax.origin));
    assert(local.origin.y == 961);
    CGSize size = fitWindow(CGSizeMake(1425, 889), area);
    CGPoint moved = windowOrigin(CGPointMake(492, 30), size, area);
    assert(moved.x == 15 && moved.y == 30);
    assert(size.width == 1425 && size.height == 889);
    assert(CGPointEqualToPoint(windowOrigin(moved, size, area), moved));
    size = fitWindow(CGSizeMake(1920, 1080), area);
    assert(size.width == 1440 && size.height == 810);
    CGRect above = windowCoordinates(CGRectMake(-1200, 932, 1200, 800), 932);
    moved = windowOrigin(CGPointMake(-300, -400), CGSizeMake(1000, 600), above);
    assert(moved.x == -1000 && moved.y == -600);
    CGSize wanted = CGSizeMake(800, 400);
    size = constrainedWindow(wanted, CGSizeMake(900, 400), area);
    assert(size.width == 900 && size.height == 450);
    size = constrainedWindow(wanted, CGSizeMake(800, 320), area);
    assert(size.width == 640 && size.height == 320);
    size = constrainedWindow(wanted, CGSizeMake(800, 800), area);
    assert(size.width == 1440 && size.height == 800);
    assert(CGPointEqualToPoint(windowOrigin(moved, CGSizeMake(1600, 1000), area), area.origin));

    CGRect paddedMenu = CGRectMake(520, 581, 446, 413);
    CGRect tightMenu = CGRectMake(595, 656, 296, 263);
    assert(CGRectEqualToRect(popupBounds(paddedMenu, tightMenu), tightMenu));
    assert(CGRectEqualToRect(popupBounds(paddedMenu, CGRectZero), paddedMenu));
    assert(CGRectEqualToRect(popupBounds(paddedMenu, CGRectMake(0, 0, 100, 100)), paddedMenu));
    assert(CGRectEqualToRect(groupCaptureRect(CGRectMake(38, 38, 912, 950), display),
                             CGRectMake(38, 38, 912, 894)));
    assert(CGRectEqualToRect(groupCaptureRect(CGRectMake(38, 38, 912, 889), display),
                             CGRectMake(38, 38, 912, 889)));

    // Floating / modal-panel layer classification.
    assert(!companionIsFloatingLayer(kCGNormalWindowLevel));
    assert(companionIsFloatingLayer(kCGFloatingWindowLevel));
    assert(companionIsFloatingLayer(kCGModalPanelWindowLevel));
    assert(!companionIsFloatingLayer(kCGPopUpMenuWindowLevel));
    assert(companionIsPopupLayer(kCGPopUpMenuWindowLevel));
    assert(!companionIsPopupLayer(kCGFloatingWindowLevel));

    // Layer-0 provenance transient admission: strict causality and overlap.
    assert(companionIsProvenanceTransient(true, true, 100.10, 100.00, 0.0, 100.20));
    assert(companionIsProvenanceTransient(true, true, 102.05, 100.00, 102.00, 102.15));
    assert(!companionIsProvenanceTransient(false, true, 100.10, 100.00, 0.0, 100.20));
    assert(!companionIsProvenanceTransient(true, false, 100.10, 100.00, 0.0, 100.20));
    // Pre-existing window (appearedAt == 0) or appeared before remote input.
    assert(!companionIsProvenanceTransient(true, true, 0.0, 100.00, 0.0, 100.20));
    assert(!companionIsProvenanceTransient(true, true, 99.95, 100.00, 100.05, 100.20));
    // Too late after input or stale appearance.
    assert(!companionIsProvenanceTransient(true, true, 101.60, 100.00, 0.0, 101.70));
    assert(!companionIsProvenanceTransient(true, true, 100.10, 100.00, 0.0, 102.50));
}
