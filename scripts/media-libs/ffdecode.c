#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/imgutils.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

static uint64_t fnv = 0xcbf29ce484222325ULL;

static void hash(const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) {
        fnv ^= p[i];
        fnv *= 0x100000001b3ULL;
    }
}

static double goertzel(const int16_t *s, int n, double rate, double freq) {
    double k = 2.0 * cos(2.0 * M_PI * freq / rate), a = 0, b = 0;
    for (int i = 0; i < n; i++) {
        double c = s[i] / 32768.0 + k * a - b;
        b = a;
        a = c;
    }
    return a * a + b * b - k * a * b;
}

static AVCodecContext *open_decoder(AVFormatContext *fmt, int index) {
    const AVCodecParameters *par = fmt->streams[index]->codecpar;
    const AVCodec *codec = avcodec_find_decoder(par->codec_id);
    if (!codec) return NULL;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx || avcodec_parameters_to_context(ctx, par) < 0 || avcodec_open2(ctx, codec, NULL) < 0) return NULL;
    return ctx;
}

static int16_t pcm[48000 * 8];
static int pcm_len;
static int frames;
static int rgb_sum = -1;

static void video_frame(AVFrame *f) {
    int cw = (f->width + 1) / 2, ch = (f->height + 1) / 2;
    for (int y = 0; y < f->height; y++) hash(f->data[0] + y * f->linesize[0], f->width);
    for (int p = 1; p < 3; p++)
        for (int y = 0; y < ch; y++) hash(f->data[p] + y * f->linesize[p], cw);
    if (frames == 0) {
        struct SwsContext *sws = sws_getContext(f->width, f->height, f->format, 64, 48, AV_PIX_FMT_RGB24, SWS_BILINEAR, NULL, NULL, NULL);
        uint8_t *dst[4];
        int stride[4];
        if (sws && av_image_alloc(dst, stride, 64, 48, AV_PIX_FMT_RGB24, 16) >= 0) {
            sws_scale(sws, (const uint8_t *const *)f->data, f->linesize, 0, f->height, dst, stride);
            long sum = 0;
            for (int y = 0; y < 48; y++)
                for (int x = 0; x < 64 * 3; x++) sum += dst[0][y * stride[0] + x];
            rgb_sum = (int)(sum / (64 * 48 * 3));
            av_freep(&dst[0]);
        }
        sws_freeContext(sws);
    }
    frames++;
}

static void audio_frame(SwrContext *swr, AVFrame *f) {
    int room = (int)(sizeof pcm / sizeof pcm[0]) - pcm_len;
    if (room <= 0) return;
    uint8_t *out = (uint8_t *)(pcm + pcm_len);
    int got = swr_convert(swr, &out, room, (const uint8_t **)f->extended_data, f->nb_samples);
    if (got > 0) pcm_len += got;
}

static void drain(AVCodecContext *ctx, AVFrame *f, int video, SwrContext *swr) {
    while (avcodec_receive_frame(ctx, f) == 0) {
        if (video) video_frame(f);
        else audio_frame(swr, f);
        av_frame_unref(f);
    }
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, argv[1], NULL, NULL) < 0 || avformat_find_stream_info(fmt, NULL) < 0) {
        printf("cannot open %s\n", argv[1]);
        return 1;
    }
    int v = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    int a = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (v < 0) {
        printf("no video stream\n");
        return 1;
    }
    AVCodecContext *vc = open_decoder(fmt, v), *ac = a >= 0 ? open_decoder(fmt, a) : NULL;
    if (!vc) {
        printf("no video decoder\n");
        return 1;
    }
    SwrContext *swr = NULL;
    if (ac) {
        AVChannelLayout mono = AV_CHANNEL_LAYOUT_MONO;
        if (swr_alloc_set_opts2(&swr, &mono, AV_SAMPLE_FMT_S16, 48000, &ac->ch_layout, ac->sample_fmt, ac->sample_rate, 0, NULL) < 0 || swr_init(swr) < 0) {
            printf("swresample failed\n");
            return 1;
        }
    }
    AVPacket *pkt = av_packet_alloc();
    AVFrame *f = av_frame_alloc();
    while (av_read_frame(fmt, pkt) >= 0) {
        if (pkt->stream_index == v && avcodec_send_packet(vc, pkt) == 0) drain(vc, f, 1, NULL);
        else if (ac && pkt->stream_index == a && avcodec_send_packet(ac, pkt) == 0) drain(ac, f, 0, swr);
        av_packet_unref(pkt);
    }
    avcodec_send_packet(vc, NULL);
    drain(vc, f, 1, NULL);
    if (ac) {
        avcodec_send_packet(ac, NULL);
        drain(ac, f, 0, swr);
    }
    printf("demuxer %s video %s %dx%d frames %d fnv %016llx rgb %d\n", fmt->iformat->name, vc->codec->name, vc->width, vc->height, frames,
           (unsigned long long)fnv, rgb_sum);
    if (ac) {
        double t = goertzel(pcm, pcm_len, 48000, 440), o = goertzel(pcm, pcm_len, 48000, 1000);
        printf("audio %s samples %d tone %s\n", ac->codec->name, pcm_len, t > 100 * o && pcm_len > 24000 ? "440" : "missing");
    }
    printf("avcodec %s\n", av_version_info());
    return frames > 0 && rgb_sum > 0 ? 0 : 1;
}
