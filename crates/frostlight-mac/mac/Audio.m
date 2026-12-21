#import "Host.h"
#import <opus/opus.h>
#include <stdatomic.h>

// ScreenCaptureKit supplies 48 kHz Float32 PCM in variable-sized buffers.
// Accumulate exactly one 20 ms stereo frame before handing it to Opus.
// Odd generations are muted. Even a mute/unmute between callbacks must
// discard the partial frame and the encoder's lookahead.
static atomic_uint generation;
static unsigned capturing;
static OpusEncoder *encoder;
static float pcm[AUDIO_FRAMES * 2];
static int filled;
static uint64_t firstSampleUs;

void muteAudio(bool value) {
    if ((atomic_load(&generation) & 1) != value)
        atomic_fetch_add(&generation, 1);
}

bool prepareAudio(void) {
    int error;
    encoder = opus_encoder_create(AUDIO_RATE, 2, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &error);
    if (!encoder)
        return false;
    if (opus_encoder_ctl(encoder, OPUS_SET_BITRATE(192000)) != OPUS_OK ||
        opus_encoder_ctl(encoder, OPUS_SET_COMPLEXITY(9)) != OPUS_OK) {
        opus_encoder_destroy(encoder);
        encoder = NULL;
        return false;
    }
    return true;
}

static void sendAudio(void) {
    uint8_t packet[MAX_OPUS];
    int n = opus_encode_float(encoder, pcm, AUDIO_FRAMES, packet, MAX_OPUS);
    if (n <= 0 || atomic_load(&generation) != capturing)
        return;
    frostlightMedia(packet, n, firstSampleUs, 0, true);
}

void captureAudio(CMSampleBufferRef sample) {
    unsigned current = atomic_load(&generation);
    if (!encoder || (current & 1))
        return;
    if (current != capturing) {
        filled = 0;
        opus_encoder_ctl(encoder, OPUS_RESET_STATE);
        capturing = current;
    }
    const AudioStreamBasicDescription *format =
        CMAudioFormatDescriptionGetStreamBasicDescription(CMSampleBufferGetFormatDescription(sample));
    if (!format || format->mFormatID != kAudioFormatLinearPCM ||
        !(format->mFormatFlags & kAudioFormatFlagIsFloat) || format->mBitsPerChannel != 32 ||
        format->mSampleRate != AUDIO_RATE || format->mChannelsPerFrame != 2)
        return;

    struct {
        AudioBufferList list;
        AudioBuffer extra;
    } buffers = {0};

    // CoreMedia can reject a two-buffer list for interleaved stereo.
    size_t size = (format->mFormatFlags & kAudioFormatFlagIsNonInterleaved)
                      ? sizeof buffers : sizeof(AudioBufferList);
    CMBlockBufferRef block = NULL;
    if (CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sample, NULL, &buffers.list,
                                                                size, NULL, NULL, 0, &block))
        return;
    AudioBufferList *list = &buffers.list;
    bool planar = list->mNumberBuffers == 2;
    if (planar || list->mNumberBuffers == 1) {
        const AudioBuffer *left = &list->mBuffers[0], *right = &list->mBuffers[planar ? 1 : 0];
        int stride = planar ? 1 : 2;
        size_t count = MIN(left->mDataByteSize, right->mDataByteSize) / (stride * sizeof(float));
        const float *l = left->mData, *r = right->mData;
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        int64_t start = CMTimeConvertScale(pts, 1000000, 0).value;
        for (size_t i = 0; l && r && i < count; i++) {
            if (!filled)
                firstSampleUs = start + i * 1000000 / AUDIO_RATE;
            pcm[2 * filled] = l[stride * i];
            pcm[2 * filled + 1] = r[stride * i + stride - 1];
            if (++filled == AUDIO_FRAMES) {
                sendAudio();
                filled = 0;
            }
        }
    }
    CFRelease(block);
}

// Opt-in synthetic worker only. No capture, device or playback involved.
void startPatternAudio(void) {
    if (!prepareAudio())
        exit(2);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        double start = NSProcessInfo.processInfo.systemUptime;
        for (uint64_t packet = 0;; packet++) {
            @autoreleasepool {
                double wait = start + packet * 0.02 - NSProcessInfo.processInfo.systemUptime;
                if (wait > 0)
                    [NSThread sleepForTimeInterval:wait];
                firstSampleUs = packet * 20000;
                for (int i = 0; i < AUDIO_FRAMES; i++) {
                    pcm[2*i] = 0.1 * sin(i * 2 * M_PI * 400 / AUDIO_RATE);
                    pcm[2*i+1] = 0.1 * sin(i * 2 * M_PI * 1200 / AUDIO_RATE);
                }
                sendAudio();
            }
        }
    });
}
