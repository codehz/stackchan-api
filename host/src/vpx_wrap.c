#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <vpx/vp8cx.h>
#include <vpx/vpx_encoder.h>

struct VpxEnc {
    vpx_codec_ctx_t ctx;
    unsigned w;
    unsigned h;
};

struct VpxEnc *stackchan_vpx_new(unsigned w, unsigned h, unsigned bitrate_kbps) {
    if (w % 2 != 0 || h % 2 != 0) {
        return NULL;
    }
    const vpx_codec_iface_t *iface = vpx_codec_vp8_cx();
    vpx_codec_enc_cfg_t cfg;
    if (vpx_codec_enc_config_default(iface, &cfg, 0) != VPX_CODEC_OK) {
        return NULL;
    }
    cfg.g_w = w;
    cfg.g_h = h;
    cfg.g_timebase.num = 1;
    cfg.g_timebase.den = 1000;
    cfg.rc_target_bitrate = bitrate_kbps;
    cfg.g_threads = 4;
    cfg.g_error_resilient = VPX_ERROR_RESILIENT_DEFAULT;

    struct VpxEnc *enc = calloc(1, sizeof(*enc));
    if (enc == NULL) {
        return NULL;
    }
    enc->w = w;
    enc->h = h;
    if (vpx_codec_enc_init(&enc->ctx, iface, &cfg, 0) != VPX_CODEC_OK) {
        free(enc);
        return NULL;
    }
    return enc;
}

int stackchan_vpx_encode(
    struct VpxEnc *enc,
    int64_t pts,
    const uint8_t *i420,
    uint8_t *out,
    int out_cap
) {
    if (enc == NULL || i420 == NULL || out == NULL) {
        return -1;
    }
    vpx_image_t img;
    if (vpx_img_wrap(&img, VPX_IMG_FMT_I420, enc->w, enc->h, 1, (unsigned char *)i420) == NULL) {
        return -1;
    }
    if (vpx_codec_encode(&enc->ctx, &img, pts, 1, 0, VPX_DL_REALTIME) != VPX_CODEC_OK) {
        return -1;
    }
    int written = 0;
    vpx_codec_iter_t iter = NULL;
    const vpx_codec_cx_pkt_t *pkt;
    while ((pkt = vpx_codec_get_cx_data(&enc->ctx, &iter)) != NULL) {
        if (pkt->kind != VPX_CODEC_CX_FRAME_PKT) {
            continue;
        }
        int n = (int)pkt->data.frame.sz;
        if (written + n > out_cap) {
            return -1;
        }
        memcpy(out + written, pkt->data.frame.buf, (size_t)n);
        written += n;
    }
    return written;
}

void stackchan_vpx_free(struct VpxEnc *enc) {
    if (enc == NULL) {
        return;
    }
    vpx_codec_destroy(&enc->ctx);
    free(enc);
}
