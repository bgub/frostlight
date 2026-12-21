#define FROSTLIGHT_PASTEBOARD_TEST
#import "../crates/frostlight-mac/mac/Clipboard.m"
#include <assert.h>

int main(void) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard pasteboardWithUniqueName];
        NSData *text = [@"Tfrostlight 👋\n" dataUsingEncoding:NSUTF8StringEncoding];
        assert(writePasteboard(pb, text));
        assert([readPasteboard(pb, NO) isEqual:text]);
        assert(!readPasteboard(pb, YES));
        uint8_t bytes[] = {'F', 0, 3, 0, 0, 0, 2, 'a', '.', 'b', 0, 255};
        NSData *file = [NSData dataWithBytes:bytes length:sizeof bytes];
        assert(writePasteboard(pb, file));
        assert([readPasteboard(pb, YES) isEqual:file]);
        NSURL *url = [[pb readObjectsForClasses:@[ NSURL.class ] options:nil] firstObject];
        [NSFileManager.defaultManager removeItemAtURL:url.URLByDeletingLastPathComponent error:nil];
        bytes[7] = '/';
        assert(!writePasteboard(pb, [NSData dataWithBytes:bytes length:sizeof bytes]));
        assert(!writePasteboard(pb, [file subdataWithRange:NSMakeRange(0, 9)]));
        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
                                                                        pixelsWide:4
                                                                        pixelsHigh:4
                                                                     bitsPerSample:8
                                                                   samplesPerPixel:4
                                                                          hasAlpha:YES
                                                                          isPlanar:NO
                                                                    colorSpaceName:NSDeviceRGBColorSpace
                                                                       bytesPerRow:0
                                                                      bitsPerPixel:0];
        NSMutableData *png = [NSMutableData dataWithBytes:"I" length:1];
        [png appendData:[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}]];
        assert(writePasteboard(pb, png));
        assert(((const uint8_t *)readPasteboard(pb, NO).bytes)[0] == 'I');
        [pb releaseGlobally];
    }
}
