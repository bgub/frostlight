#import "../crates/frostlight-mac/mac/Host.h"
#include <assert.h>
#include <math.h>
#import <opus/opus.h>

// An in-memory stereo signal exercises the capture callback without speakers.
static OpusDecoder *decoder;
enum { N = 480, Frames = 4 * AUDIO_RATE };
static float source[Frames][2], decoded[Frames * 2];
static int packets, payloadBytes;
static double energy[2][2];
static const int frequency[] = {400, 1200};

void frostlightMedia(const uint8_t *bytes, size_t length, uint64_t timeUs, uint64_t geometry, bool audio) {
    (void)timeUs;
    assert(audio && geometry == 0 && length > 0 && length <= 1275);
    assert((packets + 1) * AUDIO_FRAMES <= Frames);
    float *pcm = decoded + packets * AUDIO_FRAMES * 2;
    payloadBytes += length;
    assert(opus_decode_float(decoder, bytes, length, pcm, AUDIO_FRAMES, 0) ==
           AUDIO_FRAMES);
    packets++;
}

static void checkStereo(void) {
    const float *pcm = decoded + (packets - 1) * AUDIO_FRAMES * 2;
    for (int ch = 0; ch < 2; ch++)
        for (int tone = 0; tone < 2; tone++) {
            double re = 0, im = 0;
            for (int i = 0; i < AUDIO_FRAMES; i++) {
                double phase = 2 * M_PI * frequency[tone] * i / AUDIO_RATE;
                re += pcm[i * 2 + ch] * cos(phase);
                im += pcm[i * 2 + ch] * sin(phase);
            }
            energy[ch][tone] += re * re + im * im;
        }
}

static void capture(void *data, bool planar) {
    UInt32 stride = planar ? 4 : 8;
    AudioStreamBasicDescription format = {
        .mSampleRate = AUDIO_RATE,
        .mFormatID = kAudioFormatLinearPCM,
        .mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked |
                        (planar ? kAudioFormatFlagIsNonInterleaved : 0),
        .mBytesPerPacket = stride,
        .mFramesPerPacket = 1,
        .mBytesPerFrame = stride,
        .mChannelsPerFrame = 2,
        .mBitsPerChannel = 32};
    CMAudioFormatDescriptionRef desc = NULL;
    assert(!CMAudioFormatDescriptionCreate(NULL, &format, 0, NULL, 0, NULL, NULL, &desc));
    CMBlockBufferRef block = NULL;
    size_t size = N * 2 * sizeof(float);
    assert(!CMBlockBufferCreateWithMemoryBlock(NULL, data, size, kCFAllocatorNull, NULL, 0, size, 0,
                                               &block));
    CMSampleBufferRef sample = NULL;
    assert(!CMAudioSampleBufferCreateReadyWithPacketDescriptions(NULL, block, desc, N, kCMTimeZero, NULL,
                                                                 &sample));
    captureAudio(sample);
    CFRelease(sample);
    CFRelease(block);
    CFRelease(desc);
}

// Interleaved multitone stereo and a centered voiced harmonic signal.
// Compare the decoded waveform after the low-delay encoder's 2.5 ms lookahead.
static void fidelity(bool voice) {
    packets = payloadBytes = 0;
    muteAudio(true);
    muteAudio(false);
    assert(opus_decoder_ctl(decoder, OPUS_RESET_STATE) == OPUS_OK);
    for (int i = 0; i < Frames; i++) {
        double t = (double)i / AUDIO_RATE;
        for (int c = 0; c < 2; c++) {
            double v = 0;
            for (int k = 1; k <= 32; k++) {
                double f = voice ? (120 + 6 * sin(17 * t)) * k : (180 + 23 * c) * k + 8 * k * k;
                v += sin(2 * M_PI * f * t + k * k) * (.6 + .4 * cos((k + 5) * t)) / sqrt(k);
            }
            source[i][c] = .12 * v;
        }
    }
    for (int i = 0; i < Frames; i += N)
        capture(source[i], false);
    assert(packets * AUDIO_FRAMES == Frames);
    double power = 0, error = 0;
    for (int i = AUDIO_RATE / 2; i < Frames - 120; i++)
        for (int c = 0; c < 2; c++) {
            double a = source[i][c], diff = a - decoded[2 * (i + 120) + c];
            power += a * a;
            error += diff * diff;
        }
    double snr = 10 * log10(power / error);
    printf("%s %.2f dB SNR, %.1f kbps\n", voice ? "Voiced" : "Stereo", snr, payloadBytes * .008 / 4);
    assert(snr > 19);
}

int main(void) {
    @autoreleasepool {
        assert(prepareAudio());
        decoder = opus_decoder_create(AUDIO_RATE, 2, NULL);
        assert(decoder);

        float data[2][N];
        for (int ch = 0; ch < 2; ch++)
            for (int i = 0; i < N; i++)
                data[ch][i] = .35 * sin(2 * M_PI * frequency[ch] * i / AUDIO_RATE);
        for (int i = 0; i < 20; i++)
            capture(data, true);
        assert(packets == 10);
        checkStereo();
        assert(energy[0][0] > 20 * energy[0][1] && energy[1][1] > 20 * energy[1][0]);
        muteAudio(true);
        capture(data, true);
        capture(data, true);
        assert(packets == 10);
        muteAudio(false);
        capture(data, true);
        muteAudio(true);
        muteAudio(false);
        capture(data, true);
        assert(packets == 10);
        capture(data, true);
        assert(packets == 11);
        fidelity(false);
        fidelity(true);
        opus_decoder_destroy(decoder);
        puts("Opus stereo, framing and mute passed");
    }
}
