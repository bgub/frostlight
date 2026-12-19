// FFmpeg's public structs change between major versions. Keep field access
// here so Rust only needs opaque handles and the installed headers define ABI.
#include <SDL3/SDL.h>
#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <string.h>

// Never dereference a public FFmpeg struct using another major's layout.
bool frostlight_codec_abi(void) {
    return (avcodec_version() >> 16) == LIBAVCODEC_VERSION_MAJOR &&
           (avutil_version() >> 16) == LIBAVUTIL_VERSION_MAJOR;
}

// Window icons are optional. SDL 3.2 lacks the PNG loader, including when a
// binary built against newer headers runs on an older distribution.
#if SDL_VERSION_ATLEAST(3, 4, 0) && !defined(__APPLE__)
#pragma weak SDL_LoadPNG_IO
#endif
void frostlight_window_icon(SDL_Window *window, const uint8_t *png, size_t len) {
#if SDL_VERSION_ATLEAST(3, 4, 0)
#if !defined(__APPLE__)
    if (!SDL_LoadPNG_IO || !len)
        return;
#else
    if (!len)
        return;
#endif
    SDL_IOStream *io = SDL_IOFromConstMem(png, len);
    SDL_Surface *surface = io ? SDL_LoadPNG_IO(io, true) : NULL;
    if (surface) {
        SDL_SetWindowIcon(window, surface);
        SDL_DestroySurface(surface);
    }
#else
    (void)window;
    (void)png;
    (void)len;
#endif
}

// Never let FFmpeg silently switch reference pools in the middle of a GOP.
// The caller owns a replayable set of compressed packets for that transition.
#ifdef __APPLE__
#define FROSTLIGHT_HW_PIX_FMT AV_PIX_FMT_VIDEOTOOLBOX
#define FROSTLIGHT_HW_DEVICE AV_HWDEVICE_TYPE_VIDEOTOOLBOX
#else
#define FROSTLIGHT_HW_PIX_FMT AV_PIX_FMT_VAAPI
#define FROSTLIGHT_HW_DEVICE AV_HWDEVICE_TYPE_VAAPI
#endif

static enum AVPixelFormat hw_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    (void)ctx;
    for (; *formats != AV_PIX_FMT_NONE; ++formats)
        if (*formats == FROSTLIGHT_HW_PIX_FMT)
            return *formats;
    return AV_PIX_FMT_NONE;
}

AVCodecContext *frostlight_decoder(bool hw) {
    // libopenh264 can hold the first IDR until the next packet. The host
    // waits for its ACK, and the viewer needs the SPS color matrix now.
    const AVCodec *codec = avcodec_find_decoder_by_name("h264");
    if (!codec)
        return NULL;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx)
        return NULL;
    ctx->thread_count = hw ? 1 : 4;
    ctx->thread_type = FF_THREAD_SLICE;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->max_pixels = 4096 * 4096;
    if (hw) {
        if (av_hwdevice_ctx_create(&ctx->hw_device_ctx, FROSTLIGHT_HW_DEVICE, NULL, NULL, 0) < 0) {
            avcodec_free_context(&ctx);
            return NULL;
        }
        ctx->get_format = hw_format;
        ctx->err_recognition |= AV_EF_EXPLODE;
    }
    if (avcodec_open2(ctx, codec, NULL) < 0)
        avcodec_free_context(&ctx);
    return ctx;
}

uint8_t *frostlight_packet(AVPacket *packet, int size) {
    av_packet_unref(packet);
    return av_new_packet(packet, size) < 0 ? NULL : packet->data;
}

// The mapped surface can have extra columns and rows. Copy just the visible
// picture into a refcounted IYUV frame before crossing to the SDL thread.
static int download(AVFrame *frame) {
    AVFrame *mapped = av_frame_alloc();
    if (!mapped)
        return AVERROR(ENOMEM);
#ifdef __APPLE__
    int result = av_hwframe_transfer_data(mapped, frame, 0);
#else
    mapped->format = AV_PIX_FMT_NV12;
    int result = av_hwframe_map(mapped, frame, AV_HWFRAME_MAP_READ);
#endif
    int w = frame->width, h = frame->height;
    enum AVColorSpace matrix = frame->colorspace;
    bool ok_fmt = mapped->format == AV_PIX_FMT_NV12 || mapped->format == AV_PIX_FMT_YUV420P;
    if (result < 0 || !ok_fmt || !mapped->data[0] || !mapped->data[1] ||
        (mapped->format == AV_PIX_FMT_YUV420P && (!mapped->data[2] || mapped->linesize[2] < w / 2)) ||
        w < 2 || h < 2 || w > 4096 || h > 4096 || ((w | h) & 1) ||
        mapped->linesize[0] < w || mapped->height < h || mapped->width < w ||
        (mapped->format == AV_PIX_FMT_NV12 && mapped->linesize[1] < w) ||
        (mapped->format == AV_PIX_FMT_YUV420P && mapped->linesize[1] < w / 2)) {
        av_frame_free(&mapped);
        return result < 0 ? result : AVERROR_INVALIDDATA;
    }
    av_frame_unref(frame);
    frame->width = w;
    frame->height = h;
    frame->format = AV_PIX_FMT_YUV420P;
    frame->colorspace = matrix;
    result = av_frame_get_buffer(frame, 32);
    if (result >= 0) {
        av_image_copy_plane(frame->data[0], frame->linesize[0], mapped->data[0], mapped->linesize[0], w, h);
        if (mapped->format == AV_PIX_FMT_YUV420P) {
            av_image_copy_plane(frame->data[1], frame->linesize[1], mapped->data[1], mapped->linesize[1], w / 2,
                                h / 2);
            av_image_copy_plane(frame->data[2], frame->linesize[2], mapped->data[2], mapped->linesize[2], w / 2,
                                h / 2);
        } else {
            for (int y = 0; y < h / 2; ++y) {
                const uint8_t *restrict uv = mapped->data[1] + y * mapped->linesize[1];
                uint8_t *restrict u = frame->data[1] + y * frame->linesize[1];
                uint8_t *restrict v = frame->data[2] + y * frame->linesize[2];
                for (int x = 0; x < w / 2; ++x) {
                    u[x] = uv[2 * x];
                    v[x] = uv[2 * x + 1];
                }
            }
        }
    }
    av_frame_free(&mapped);
    return result;
}

int frostlight_receive(AVCodecContext *ctx, AVFrame *frame, int *w, int *h, SDL_Colorspace *color) {
    int result = avcodec_receive_frame(ctx, frame);
    if (result == AVERROR(EAGAIN))
        return 0;
    if (result < 0)
        return result;
    if (ctx->hw_device_ctx) {
        if (frame->format != FROSTLIGHT_HW_PIX_FMT || frame->decode_error_flags ||
            (frame->flags & AV_FRAME_FLAG_CORRUPT))
            return AVERROR_INVALIDDATA;
        result = download(frame);
        if (result < 0)
            return result;
    }
    if (frame->format != AV_PIX_FMT_YUV420P)
        return AVERROR_INVALIDDATA;
    *color = frame->colorspace == AVCOL_SPC_BT709 ? SDL_COLORSPACE_BT709_LIMITED
                                                   : SDL_COLORSPACE_BT601_LIMITED;
    *w = frame->width;
    *h = frame->height;
    return 1;
}

bool frostlight_upload(SDL_Texture *texture, const AVFrame *frame) {
    return SDL_UpdateYUVTexture(texture, NULL, frame->data[0], frame->linesize[0], frame->data[1],
                                frame->linesize[1], frame->data[2], frame->linesize[2]);
}

// Used by the opt-in hardware equivalence test. Ignore row padding.
bool frostlight_same_picture(const AVFrame *a, const AVFrame *b) {
    if (a->width != b->width || a->height != b->height || a->format != AV_PIX_FMT_YUV420P ||
        b->format != AV_PIX_FMT_YUV420P)
        return false;
    for (int i = 0; i < 3; ++i) {
        int rows = i ? a->height / 2 : a->height;
        int bytes = i ? a->width / 2 : a->width;
        for (int y = 0; y < rows; ++y)
            if (memcmp(a->data[i] + y * a->linesize[i], b->data[i] + y * b->linesize[i], bytes))
                return false;
    }
    return true;
}
