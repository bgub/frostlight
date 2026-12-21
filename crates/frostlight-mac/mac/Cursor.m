#import "Host.h"
#import "DisplayPolicy.h"

// CUR2: remote width and height, cursor width, height, hotspot x/y in points (big-endian uint16), then
// top-down straight RGBA at twice the logical resolution.
static NSData *cursorPacket(NSCursor *cursor, CGSize bounds) {
    NSImage *image = cursor.image;
    int w = lround(image.size.width), h = lround(image.size.height);
    if (w < 1 || h < 1 || w > MAX_CURSOR || h > MAX_CURSOR)
        return nil;
    NSPoint p = cursor.hotSpot;
    uint16_t info[] = {htons((uint16_t)bounds.width), htons((uint16_t)bounds.height),
                       htons(w), htons(h), htons(MAX(0, MIN(w - 1, lround(p.x)))),
                       htons(MAX(0, MIN(h - 1, lround(p.y))))};
    NSMutableData *packet = [NSMutableData dataWithLength:sizeof info + 16 * w * h];
    uint8_t *bytes = packet.mutableBytes;
    memcpy(bytes, info, sizeof info);
    bytes += sizeof info;
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef ctx = CGBitmapContextCreate(bytes, 2 * w, 2 * h, 8, 8 * w, space,
                                             kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(space);
    if (!ctx)
        return nil;
    CGContextScaleCTM(ctx, 2, 2);
    [NSGraphicsContext saveGraphicsState];
    NSGraphicsContext.currentContext = [NSGraphicsContext graphicsContextWithCGContext:ctx flipped:NO];
    [image drawInRect:NSMakeRect(0, 0, w, h)
             fromRect:NSZeroRect
            operation:NSCompositingOperationCopy
             fraction:1];
    [NSGraphicsContext restoreGraphicsState];
    CGContextRelease(ctx);
    for (int i = 0; i < 16 * w * h; i += 4) {
        int a = bytes[i + 3];
        if (a && a < 255)
            for (int j = 0; j < 3; j++)
                bytes[i + j] = MIN(255, (bytes[i + j] * 255 + a / 2) / a);
    }
    return packet;
}

void watchCursor(BOOL bench, CGDirectDisplayID screen) {
    __block NSData *last = nil;
    __block int index = 0;
    NSArray *fixtures = @[
        NSCursor.arrowCursor, NSCursor.pointingHandCursor, NSCursor.IBeamCursor,
        [NSCursor columnResizeCursorInDirections:NSHorizontalDirectionsAll]
    ];
    void (^sample)(NSTimer *) = ^(NSTimer *timer __unused) {
        if (!mainMirrorReady())
            return;
        NSCursor *cursor = bench ? fixtures[index++ % fixtures.count] : NSCursor.currentSystemCursor;
        CGSize size = inputBounds(screen).size;
        if (size.width < 1 || size.height < 1)
            return;
        NSData *packet = cursorPacket(cursor, size) ?: cursorPacket(NSCursor.arrowCursor, size);
        if (!packet || [packet isEqualToData:last])
            return;
        last = packet;
        frostlightRecord(RECORD_CURSOR, packet.bytes, packet.length);
    };
    [NSTimer scheduledTimerWithTimeInterval:bench ? .5 : 1. / 30 repeats:YES block:sample];
}
