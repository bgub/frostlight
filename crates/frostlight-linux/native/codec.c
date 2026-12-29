// FFmpeg's public structs change between major versions. Keep field access
// here so Rust only needs opaque handles and the installed headers define ABI.
#include <SDL3/SDL.h>
#include <SDL3/SDL_egl.h>
#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <libavutil/imgutils.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifndef GL_NO_ERROR
#define GL_NO_ERROR 0
#endif
#ifndef GL_TEXTURE_2D
#define GL_TEXTURE_2D 0x0DE1
#endif
#ifndef GL_GREEN
#define GL_GREEN 0x1904
#endif
#ifndef GL_EXTENSIONS
#define GL_EXTENSIONS 0x1F03
#endif
#ifndef GL_TEXTURE_BINDING_2D
#define GL_TEXTURE_BINDING_2D 0x8069
#endif
#ifndef GL_MAJOR_VERSION
#define GL_MAJOR_VERSION 0x821B
#endif
#ifndef GL_MINOR_VERSION
#define GL_MINOR_VERSION 0x821C
#endif
#ifndef GL_NUM_EXTENSIONS
#define GL_NUM_EXTENSIONS 0x821D
#endif
#ifndef GL_TEXTURE0
#define GL_TEXTURE0 0x84C0
#endif
#ifndef GL_ACTIVE_TEXTURE
#define GL_ACTIVE_TEXTURE 0x84E0
#endif
#ifndef GL_TEXTURE_SWIZZLE_A
#define GL_TEXTURE_SWIZZLE_A 0x8E45
#endif

#define FROSTLIGHT_FOURCC(a, b, c, d)                                                              \
    ((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24))
#define FROSTLIGHT_DRM_FORMAT_R8 FROSTLIGHT_FOURCC('R', '8', ' ', ' ')
#define FROSTLIGHT_DRM_FORMAT_GR88 FROSTLIGHT_FOURCC('G', 'R', '8', '8')
#define FROSTLIGHT_DRM_FORMAT_NV12 FROSTLIGHT_FOURCC('N', 'V', '1', '2')
#define FROSTLIGHT_DRM_FORMAT_MOD_LINEAR 0ULL
#define FROSTLIGHT_DRM_FORMAT_MOD_INVALID ((1ULL << 56) - 1)

typedef unsigned int GLenum;
typedef unsigned int GLuint;
typedef int GLint;

typedef const char *(EGLAPIENTRYP PFN_eglQueryString)(EGLDisplay dpy, EGLint name);
typedef void (*PFN_glActiveTexture)(GLenum texture);
typedef void (*PFN_glBindTexture)(GLenum target, GLuint texture);
typedef void (*PFN_glTexParameteri)(GLenum target, GLenum pname, GLint param);
typedef void (*PFN_glGetIntegerv)(GLenum pname, GLint *data);
typedef GLenum (*PFN_glGetError)(void);
typedef const unsigned char *(*PFN_glGetString)(GLenum name);
typedef const unsigned char *(*PFN_glGetStringi)(GLenum name, GLuint index);
typedef void (*PFN_glEGLImageTargetTexture2DOES)(GLenum target, void *image);

struct dmabuf_plane {
    int fd;
    ptrdiff_t offset;
    ptrdiff_t pitch;
    uint64_t modifier;
};

typedef struct FrostlightDmabuf {
    EGLDisplay dpy;
    bool is_gles2;
    bool has_modifiers;
    PFNEGLCREATEIMAGEKHRPROC create_image;
    PFNEGLDESTROYIMAGEKHRPROC destroy_image;
    PFN_glEGLImageTargetTexture2DOES image_target_tex2d;
    PFN_glActiveTexture active_texture;
    PFN_glBindTexture bind_texture;
    PFN_glTexParameteri tex_parameteri;
    PFN_glGetIntegerv get_integerv;
    PFN_glGetError get_error;
} FrostlightDmabuf;

// Never dereference a public FFmpeg struct using another major's layout.
bool frostlight_codec_abi(void) {
    return (avcodec_version() >> 16) == LIBAVCODEC_VERSION_MAJOR &&
           (avutil_version() >> 16) == LIBAVUTIL_VERSION_MAJOR;
}

// Window icons are optional. SDL 3.2 lacks the PNG loader, including when a
// binary built against newer headers runs on an older distribution.
#if SDL_VERSION_ATLEAST(3, 4, 0)
#pragma weak SDL_LoadPNG_IO
#endif
void frostlight_window_icon(SDL_Window *window, const uint8_t *png, size_t len) {
#if SDL_VERSION_ATLEAST(3, 4, 0)
    if (!SDL_LoadPNG_IO || !len)
        return;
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
static enum AVPixelFormat va_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    (void)ctx;
    for (; *formats != AV_PIX_FMT_NONE; ++formats)
        if (*formats == AV_PIX_FMT_VAAPI)
            return *formats;
    return AV_PIX_FMT_NONE;
}

AVCodecContext *frostlight_decoder(bool vaapi) {
    // libopenh264 can hold the first IDR until the next packet. The host
    // waits for its ACK, and the viewer needs the SPS color matrix now.
    const AVCodec *codec = avcodec_find_decoder_by_name("h264");
    if (!codec)
        return NULL;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx)
        return NULL;
    ctx->thread_count = vaapi ? 1 : 4;
    ctx->thread_type = FF_THREAD_SLICE;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->max_pixels = 4096 * 4096;
    if (vaapi) {
        if (av_hwdevice_ctx_create(&ctx->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI, NULL, NULL, 0) < 0) {
            avcodec_free_context(&ctx);
            return NULL;
        }
        // Keep extra VA surfaces for the pending slot, active displayed frame,
        // and the retiring in-flight GPU frame without starving AVD's pool.
        ctx->extra_hw_frames = 4;
        ctx->get_format = va_format;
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

static bool valid_dimensions(int w, int h) {
    return w >= 2 && h >= 2 && w <= 4096 && h <= 4096 && ((w | h) & 1) == 0;
}

static bool extract_nv12_planes(const AVFrame *drm, struct dmabuf_plane out[2]) {
    if (!drm || drm->format != AV_PIX_FMT_DRM_PRIME || !drm->data[0])
        return false;
    int w = drm->width, h = drm->height;
    if (!valid_dimensions(w, h))
        return false;
    const AVDRMFrameDescriptor *desc = (const AVDRMFrameDescriptor *)drm->data[0];
    if (desc->nb_objects < 1 || desc->nb_objects > AV_DRM_MAX_PLANES)
        return false;
    const AVDRMPlaneDescriptor *src[2] = {NULL, NULL};
    if (desc->nb_layers == 2 && desc->layers[0].format == FROSTLIGHT_DRM_FORMAT_R8 &&
        desc->layers[1].format == FROSTLIGHT_DRM_FORMAT_GR88 && desc->layers[0].nb_planes == 1 &&
        desc->layers[1].nb_planes == 1) {
        src[0] = &desc->layers[0].planes[0];
        src[1] = &desc->layers[1].planes[0];
    } else if (desc->nb_layers == 1 && desc->layers[0].format == FROSTLIGHT_DRM_FORMAT_NV12 &&
               desc->layers[0].nb_planes == 2) {
        src[0] = &desc->layers[0].planes[0];
        src[1] = &desc->layers[0].planes[1];
    } else {
        return false;
    }
    for (int i = 0; i < 2; ++i) {
        int oi = src[i]->object_index;
        if (oi < 0 || oi >= desc->nb_objects)
            return false;
        const AVDRMObjectDescriptor *obj = &desc->objects[oi];
        if (obj->fd < 0 || src[i]->offset < 0 || src[i]->pitch < w ||
            src[i]->offset > INT_MAX || src[i]->pitch > INT_MAX)
            return false;
        uint64_t rows = (uint64_t)(i == 0 ? h : h / 2);
        uint64_t end = (uint64_t)src[i]->offset + (uint64_t)src[i]->pitch * (rows - 1) + (uint64_t)w;
        if (obj->size > 0 && end > obj->size)
            return false;
        out[i].fd = obj->fd;
        out[i].offset = src[i]->offset;
        out[i].pitch = src[i]->pitch;
        out[i].modifier = obj->format_modifier;
    }
    return true;
}

// Fallback when a VAAPI driver cannot export a usable DRM_PRIME surface.
// Copy only the visible NV12 planes so we still skip CPU UV de-interleaving.
static int download_nv12(AVFrame *frame) {
    AVFrame *mapped = av_frame_alloc();
    if (!mapped)
        return AVERROR(ENOMEM);
    mapped->format = AV_PIX_FMT_NV12;
    int result = av_hwframe_map(mapped, frame, AV_HWFRAME_MAP_READ);
    int w = frame->width, h = frame->height;
    enum AVColorSpace matrix = frame->colorspace;
    if (result < 0 || mapped->format != AV_PIX_FMT_NV12 || !mapped->data[0] || !mapped->data[1] ||
        !valid_dimensions(w, h) || mapped->linesize[0] < w || mapped->linesize[1] < w ||
        (mapped->linesize[1] & 1) || mapped->height < h || mapped->width < w) {
        av_frame_free(&mapped);
        return result < 0 ? result : AVERROR_INVALIDDATA;
    }
    av_frame_unref(frame);
    frame->width = w;
    frame->height = h;
    frame->format = AV_PIX_FMT_NV12;
    frame->colorspace = matrix;
    result = av_frame_get_buffer(frame, 32);
    if (result >= 0) {
        av_image_copy_plane(frame->data[0], frame->linesize[0], mapped->data[0], mapped->linesize[0],
                            w, h);
        av_image_copy_plane(frame->data[1], frame->linesize[1], mapped->data[1], mapped->linesize[1],
                            w, h / 2);
    }
    av_frame_free(&mapped);
    return result;
}

int frostlight_receive(AVCodecContext *ctx, AVFrame *frame, AVFrame **drm_out, int *w, int *h,
                       SDL_Colorspace *color) {
    *drm_out = NULL;
    int result = avcodec_receive_frame(ctx, frame);
    if (result == AVERROR(EAGAIN))
        return 0;
    if (result < 0)
        return result;
    int width = frame->width, height = frame->height;
    if (!valid_dimensions(width, height))
        return AVERROR_INVALIDDATA;
    if (ctx->hw_device_ctx) {
        if (frame->format != AV_PIX_FMT_VAAPI || frame->decode_error_flags ||
            (frame->flags & AV_FRAME_FLAG_CORRUPT))
            return AVERROR_INVALIDDATA;
        AVFrame *drm = av_frame_alloc();
        if (!drm)
            return AVERROR(ENOMEM);
        drm->format = AV_PIX_FMT_DRM_PRIME;
        int mr = av_hwframe_map(drm, frame, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT);
        if (mr >= 0) {
            drm->width = width;
            drm->height = height;
            drm->colorspace = frame->colorspace;
            struct dmabuf_plane planes[2];
            if (extract_nv12_planes(drm, planes)) {
                *drm_out = drm;
            } else {
                av_frame_free(&drm);
                result = download_nv12(frame);
                if (result < 0)
                    return result;
            }
        } else {
            av_frame_free(&drm);
            result = download_nv12(frame);
            if (result < 0)
                return result;
        }
    } else if (frame->format != AV_PIX_FMT_YUV420P) {
        return AVERROR_INVALIDDATA;
    }
    *color = frame->colorspace == AVCOL_SPC_BT709 ? SDL_COLORSPACE_BT709_LIMITED
                                                   : SDL_COLORSPACE_BT601_LIMITED;
    *w = width;
    *h = height;
    return 1;
}

bool frostlight_frame_is_nv12(const AVFrame *frame) {
    return frame && (frame->format == AV_PIX_FMT_VAAPI || frame->format == AV_PIX_FMT_NV12);
}

static bool has_token(const char *list, const char *needle) {
    if (!list || !needle || !*needle)
        return false;
    size_t nlen = strlen(needle);
    const char *p = list;
    while ((p = strstr(p, needle)) != NULL) {
        bool start_ok = p == list || p[-1] == ' ';
        bool end_ok = p[nlen] == '\0' || p[nlen] == ' ';
        if (start_ok && end_ok)
            return true;
        p += nlen;
    }
    return false;
}

static bool has_gl_extension(PFN_glGetString get_string, PFN_glGetStringi get_stringi,
                             PFN_glGetIntegerv get_integerv, PFN_glGetError get_error,
                             const char *needle) {
    const char *exts = (const char *)get_string(GL_EXTENSIONS);
    if (exts)
        return has_token(exts, needle);
    while (get_error() != GL_NO_ERROR) {
    }
    if (!get_stringi)
        return false;
    GLint count = 0;
    get_integerv(GL_NUM_EXTENSIONS, &count);
    for (GLint i = 0; i < count; ++i) {
        const char *ext = (const char *)get_stringi(GL_EXTENSIONS, (GLuint)i);
        if (ext && strcmp(ext, needle) == 0)
            return true;
    }
    return false;
}

FrostlightDmabuf *frostlight_dmabuf_init(SDL_Renderer *renderer) {
#ifdef EGL_LINUX_DMA_BUF_EXT
    const char *override = getenv("FROSTLIGHT_ZEROCOPY");
    if (override && strcmp(override, "0") == 0)
        return NULL;
    if (!renderer)
        return NULL;
    const char *name = SDL_GetRendererName(renderer);
    if (!name)
        return NULL;
    bool is_gles2 = strcmp(name, "opengles2") == 0;
    if (!is_gles2 && strcmp(name, "opengl") != 0)
        return NULL;

    // Ensure the renderer's GL/EGL context is bound before querying capabilities.
    if (!SDL_GL_GetCurrentContext()) {
        SDL_RenderClear(renderer);
        SDL_FlushRenderer(renderer);
    }
    if (!SDL_GL_GetCurrentContext())
        return NULL;

    EGLDisplay dpy = (EGLDisplay)SDL_EGL_GetCurrentDisplay();
    if (dpy == EGL_NO_DISPLAY)
        return NULL;

    PFN_eglQueryString query_string = (PFN_eglQueryString)SDL_EGL_GetProcAddress("eglQueryString");
    PFNEGLCREATEIMAGEKHRPROC create_image =
        (PFNEGLCREATEIMAGEKHRPROC)SDL_EGL_GetProcAddress("eglCreateImageKHR");
    PFNEGLDESTROYIMAGEKHRPROC destroy_image =
        (PFNEGLDESTROYIMAGEKHRPROC)SDL_EGL_GetProcAddress("eglDestroyImageKHR");
    PFN_glEGLImageTargetTexture2DOES image_target_tex2d =
        (PFN_glEGLImageTargetTexture2DOES)SDL_GL_GetProcAddress("glEGLImageTargetTexture2DOES");
    PFN_glActiveTexture active_texture =
        (PFN_glActiveTexture)SDL_GL_GetProcAddress("glActiveTexture");
    PFN_glBindTexture bind_texture = (PFN_glBindTexture)SDL_GL_GetProcAddress("glBindTexture");
    PFN_glTexParameteri tex_parameteri =
        (PFN_glTexParameteri)SDL_GL_GetProcAddress("glTexParameteri");
    PFN_glGetIntegerv get_integerv = (PFN_glGetIntegerv)SDL_GL_GetProcAddress("glGetIntegerv");
    PFN_glGetError get_error = (PFN_glGetError)SDL_GL_GetProcAddress("glGetError");
    PFN_glGetString get_string = (PFN_glGetString)SDL_GL_GetProcAddress("glGetString");
    PFN_glGetStringi get_stringi = (PFN_glGetStringi)SDL_GL_GetProcAddress("glGetStringi");

    if (!query_string || !create_image || !destroy_image || !image_target_tex2d ||
        !active_texture || !bind_texture || !tex_parameteri || !get_integerv || !get_error ||
        !get_string)
        return NULL;

    const char *egl_exts = query_string(dpy, EGL_EXTENSIONS);
    if (!has_token(egl_exts, "EGL_KHR_image_base") ||
        !has_token(egl_exts, "EGL_EXT_image_dma_buf_import"))
        return NULL;
    bool has_modifiers = has_token(egl_exts, "EGL_EXT_image_dma_buf_import_modifiers");

    if (!has_gl_extension(get_string, get_stringi, get_integerv, get_error, "GL_OES_EGL_image"))
        return NULL;

    // SDL's opengl/opengles2 NV12 shader samples UV from .ra (GL_LUMINANCE_ALPHA)
    // or .rg. Swizzling A -> GREEN on a GR88 EGLImage makes both channels carry V.
    while (get_error() != GL_NO_ERROR) {
    }
    GLint major = 0, minor = 0;
    get_integerv(GL_MAJOR_VERSION, &major);
    get_integerv(GL_MINOR_VERSION, &minor);
    while (get_error() != GL_NO_ERROR) {
    }
    bool has_swizzle = is_gles2 ? (major >= 3) : (major > 3 || (major == 3 && minor >= 3));
    if (!has_swizzle) {
        has_swizzle = has_gl_extension(get_string, get_stringi, get_integerv, get_error,
                                       "GL_ARB_texture_swizzle") ||
                      has_gl_extension(get_string, get_stringi, get_integerv, get_error,
                                       "GL_EXT_texture_swizzle");
    }
    if (!has_swizzle)
        return NULL;

    FrostlightDmabuf *ctx = calloc(1, sizeof(*ctx));
    if (!ctx)
        return NULL;
    ctx->dpy = dpy;
    ctx->is_gles2 = is_gles2;
    ctx->has_modifiers = has_modifiers;
    ctx->create_image = create_image;
    ctx->destroy_image = destroy_image;
    ctx->image_target_tex2d = image_target_tex2d;
    ctx->active_texture = active_texture;
    ctx->bind_texture = bind_texture;
    ctx->tex_parameteri = tex_parameteri;
    ctx->get_integerv = get_integerv;
    ctx->get_error = get_error;
    return ctx;
#else
    (void)renderer;
    return NULL;
#endif
}

void frostlight_dmabuf_free(FrostlightDmabuf *ctx) {
    free(ctx);
}

bool frostlight_dmabuf_import(FrostlightDmabuf *ctx, SDL_Renderer *renderer, SDL_Texture *texture,
                              const AVFrame *drm) {
#ifdef EGL_LINUX_DMA_BUF_EXT
    if (!ctx || !renderer || !texture || !drm)
        return false;
    struct dmabuf_plane planes[2];
    if (!extract_nv12_planes(drm, planes))
        return false;
    for (int i = 0; i < 2; ++i) {
        if (!ctx->has_modifiers && planes[i].modifier != FROSTLIGHT_DRM_FORMAT_MOD_LINEAR &&
            planes[i].modifier != FROSTLIGHT_DRM_FORMAT_MOD_INVALID)
            return false;
    }

    // Flush queued SDL draw calls before rebinding the underlying GL textures.
    SDL_FlushRenderer(renderer);
    if (!SDL_GL_GetCurrentContext() || (EGLDisplay)SDL_EGL_GetCurrentDisplay() != ctx->dpy)
        return false;

    SDL_PropertiesID props = SDL_GetTextureProperties(texture);
    if (!props)
        return false;
    GLuint tex_y = (GLuint)SDL_GetNumberProperty(
        props,
        ctx->is_gles2 ? SDL_PROP_TEXTURE_OPENGLES2_TEXTURE_NUMBER
                      : SDL_PROP_TEXTURE_OPENGL_TEXTURE_NUMBER,
        0);
    GLuint tex_uv = (GLuint)SDL_GetNumberProperty(
        props,
        ctx->is_gles2 ? SDL_PROP_TEXTURE_OPENGLES2_TEXTURE_UV_NUMBER
                      : SDL_PROP_TEXTURE_OPENGL_TEXTURE_UV_NUMBER,
        0);
    GLenum target = (GLenum)SDL_GetNumberProperty(
        props,
        ctx->is_gles2 ? SDL_PROP_TEXTURE_OPENGLES2_TEXTURE_TARGET_NUMBER
                      : SDL_PROP_TEXTURE_OPENGL_TEXTURE_TARGET_NUMBER,
        0);
    if (!tex_y || !tex_uv || target != GL_TEXTURE_2D)
        return false;

    int w = drm->width, h = drm->height;
    static const uint32_t fourccs[2] = {FROSTLIGHT_DRM_FORMAT_R8, FROSTLIGHT_DRM_FORMAT_GR88};
    EGLImageKHR images[2] = {EGL_NO_IMAGE_KHR, EGL_NO_IMAGE_KHR};
    for (int i = 0; i < 2; ++i) {
        EGLint attrs[20];
        int n = 0;
        attrs[n++] = EGL_WIDTH;
        attrs[n++] = i == 0 ? w : w / 2;
        attrs[n++] = EGL_HEIGHT;
        attrs[n++] = i == 0 ? h : h / 2;
        attrs[n++] = EGL_LINUX_DRM_FOURCC_EXT;
        attrs[n++] = (EGLint)fourccs[i];
        attrs[n++] = EGL_DMA_BUF_PLANE0_FD_EXT;
        attrs[n++] = planes[i].fd;
        attrs[n++] = EGL_DMA_BUF_PLANE0_OFFSET_EXT;
        attrs[n++] = (EGLint)planes[i].offset;
        attrs[n++] = EGL_DMA_BUF_PLANE0_PITCH_EXT;
        attrs[n++] = (EGLint)planes[i].pitch;
        if (ctx->has_modifiers && planes[i].modifier != FROSTLIGHT_DRM_FORMAT_MOD_INVALID) {
            attrs[n++] = EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT;
            attrs[n++] = (EGLint)(planes[i].modifier & 0xffffffffu);
            attrs[n++] = EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT;
            attrs[n++] = (EGLint)(planes[i].modifier >> 32);
        }
        attrs[n++] = EGL_NONE;
        images[i] = ctx->create_image(ctx->dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
        if (images[i] == EGL_NO_IMAGE_KHR) {
            if (images[0] != EGL_NO_IMAGE_KHR)
                ctx->destroy_image(ctx->dpy, images[0]);
            return false;
        }
    }

    while (ctx->get_error() != GL_NO_ERROR) {
    }
    GLint prev_unit = GL_TEXTURE0, prev_binding = 0;
    ctx->get_integerv(GL_ACTIVE_TEXTURE, &prev_unit);
    ctx->active_texture(GL_TEXTURE0);
    ctx->get_integerv(GL_TEXTURE_BINDING_2D, &prev_binding);

    ctx->bind_texture(GL_TEXTURE_2D, tex_y);
    ctx->image_target_tex2d(GL_TEXTURE_2D, images[0]);

    ctx->bind_texture(GL_TEXTURE_2D, tex_uv);
    ctx->image_target_tex2d(GL_TEXTURE_2D, images[1]);
    ctx->tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_A, GL_GREEN);

    ctx->bind_texture(GL_TEXTURE_2D, (GLuint)prev_binding);
    ctx->active_texture((GLenum)prev_unit);

    GLenum gl_err = ctx->get_error();
    ctx->destroy_image(ctx->dpy, images[0]);
    ctx->destroy_image(ctx->dpy, images[1]);
    return gl_err == GL_NO_ERROR;
#else
    (void)ctx;
    (void)renderer;
    (void)texture;
    (void)drm;
    return false;
#endif
}

bool frostlight_upload(SDL_Texture *texture, const AVFrame *frame) {
    if (!texture || !frame) {
        SDL_SetError("Invalid video texture or frame");
        return false;
    }
    if (frame->format == AV_PIX_FMT_YUV420P) {
        return SDL_UpdateYUVTexture(texture, NULL, frame->data[0], frame->linesize[0],
                                    frame->data[1], frame->linesize[1], frame->data[2],
                                    frame->linesize[2]);
    }
    if (frame->format == AV_PIX_FMT_NV12) {
        return SDL_UpdateNVTexture(texture, NULL, frame->data[0], frame->linesize[0],
                                   frame->data[1], frame->linesize[1]);
    }
    if (frame->format == AV_PIX_FMT_VAAPI) {
        AVFrame *mapped = av_frame_alloc();
        if (!mapped) {
            SDL_SetError("Out of memory mapping VAAPI frame");
            return false;
        }
        mapped->format = AV_PIX_FMT_NV12;
        int w = frame->width, h = frame->height;
        bool ok = false;
        if (av_hwframe_map(mapped, frame, AV_HWFRAME_MAP_READ) >= 0 &&
            mapped->format == AV_PIX_FMT_NV12 && mapped->data[0] && mapped->data[1] &&
            valid_dimensions(w, h) && mapped->linesize[0] >= w && mapped->linesize[1] >= w &&
            (mapped->linesize[1] & 1) == 0 && mapped->width >= w && mapped->height >= h) {
            ok = SDL_UpdateNVTexture(texture, NULL, mapped->data[0], mapped->linesize[0],
                                     mapped->data[1], mapped->linesize[1]);
        } else {
            SDL_SetError("Failed to map VAAPI frame as NV12");
        }
        av_frame_free(&mapped);
        return ok;
    }
    SDL_SetError("Unsupported video frame pixel format %d", frame->format);
    return false;
}

static const AVFrame *map_picture(const AVFrame *src, AVFrame **owned) {
    *owned = NULL;
    if (!src)
        return NULL;
    if (src->format == AV_PIX_FMT_YUV420P || src->format == AV_PIX_FMT_NV12)
        return src;
    if (src->format == AV_PIX_FMT_VAAPI) {
        AVFrame *mapped = av_frame_alloc();
        if (!mapped)
            return NULL;
        mapped->format = AV_PIX_FMT_NV12;
        if (av_hwframe_map(mapped, src, AV_HWFRAME_MAP_READ) < 0 ||
            mapped->format != AV_PIX_FMT_NV12 || !mapped->data[0] || !mapped->data[1]) {
            av_frame_free(&mapped);
            return NULL;
        }
        *owned = mapped;
        return mapped;
    }
    return NULL;
}

// Used by the opt-in hardware equivalence test. Ignore row padding.
bool frostlight_same_picture(const AVFrame *a, const AVFrame *b) {
    if (!a || !b || a->width != b->width || a->height != b->height ||
        !valid_dimensions(a->width, a->height))
        return false;
    AVFrame *owned_a = NULL, *owned_b = NULL;
    const AVFrame *pa = map_picture(a, &owned_a);
    const AVFrame *pb = map_picture(b, &owned_b);
    bool same = false;
    if (pa && pb) {
        int w = a->width, h = a->height;
        same = true;
        for (int y = 0; y < h && same; ++y) {
            if (memcmp(pa->data[0] + y * pa->linesize[0], pb->data[0] + y * pb->linesize[0], w))
                same = false;
        }
        for (int y = 0; y < h / 2 && same; ++y) {
            if (pa->format == AV_PIX_FMT_YUV420P && pb->format == AV_PIX_FMT_YUV420P) {
                if (memcmp(pa->data[1] + y * pa->linesize[1], pb->data[1] + y * pb->linesize[1],
                           w / 2) ||
                    memcmp(pa->data[2] + y * pa->linesize[2], pb->data[2] + y * pb->linesize[2],
                           w / 2))
                    same = false;
            } else if (pa->format == AV_PIX_FMT_NV12 && pb->format == AV_PIX_FMT_NV12) {
                if (memcmp(pa->data[1] + y * pa->linesize[1], pb->data[1] + y * pb->linesize[1], w))
                    same = false;
            } else {
                const AVFrame *yuv = pa->format == AV_PIX_FMT_YUV420P ? pa : pb;
                const AVFrame *nv = pa->format == AV_PIX_FMT_NV12 ? pa : pb;
                const uint8_t *u = yuv->data[1] + y * yuv->linesize[1];
                const uint8_t *v = yuv->data[2] + y * yuv->linesize[2];
                const uint8_t *uv = nv->data[1] + y * nv->linesize[1];
                for (int x = 0; x < w / 2; ++x) {
                    if (u[x] != uv[2 * x] || v[x] != uv[2 * x + 1]) {
                        same = false;
                        break;
                    }
                }
            }
        }
    }
    av_frame_free(&owned_a);
    av_frame_free(&owned_b);
    return same;
}
