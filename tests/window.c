#include "../crates/frostlight-mac/mac/WindowGeometry.h"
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

    // Inline companion classification policy.
    CGRect parent = CGRectMake(38, 48, 1425, 889);
    CGRect preview = CGRectMake(171, 66, 1579, 1089);
    // Detached windows are never composited inline.
    CompanionCandidate base = {.wid = 2580, .layer = kCGFloatingWindowLevel, .rect = preview};
    assert(classifyCompanion(base, parent, 527, 527, 0) == CompanionIgnore);
    base.layer = kCGNormalWindowLevel;
    assert(classifyCompanion(base, parent, 527, 527, 0) == CompanionIgnore);
    // Modal dialog composites inline, and popups inside the modal also composite.
    CompanionCandidate dlg = {
        .wid = 400,
        .layer = kCGModalPanelWindowLevel,
        .rect = preview,
    };
    assert(classifyCompanion(dlg, parent, 527, 400, 400) ==
           CompanionComposite);
    CompanionCandidate menu = {
        .wid = 500,
        .layer = kCGPopUpMenuWindowLevel,
        .rect = CGRectMake(500, 500, 200, 200),
    };
    assert(classifyCompanion(menu, parent, 527, 400, 400) ==
           CompanionComposite);
    menu.unshareable = true;
    assert(classifyCompanion(menu, parent, 527, 400, 400) == CompanionIgnore);

    // A new document opens on the main display while the streamed window sits
    // on its own display. The policy has no input for either, nor for time,
    // stacking or focus.
    SpawnCandidate doc = {.mirrorNormal = true, .exposed = true, .layer = LayerNormal};
    assert(spawnPending(doc) && spawnKind(doc) == SpawnTile);
    SpawnCandidate panel = doc;
    panel.layer = LayerFloating;
    assert(spawnKind(panel) == SpawnFloat);

    SpawnCandidate unlisted = doc;
    unlisted.exposed = false; // not yet listed: stays pending
    assert(spawnPending(unlisted) && spawnKind(unlisted) == SpawnNone);
    SpawnCandidate no[6] = {doc, doc, doc, doc, doc, doc};
    no[0].mirrorNormal = false;
    no[1].preexisting = true;
    no[2].handled = true;
    no[3].attached = true;
    no[4].dialog = true;
    no[5].layer = LayerOther;
    for (int i = 0; i < 6; ++i)
        assert(!spawnPending(no[i]) && spawnKind(no[i]) == SpawnNone);
}
