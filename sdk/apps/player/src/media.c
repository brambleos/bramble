#define _GNU_SOURCE
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libavutil/display.h>
#include <libswscale/swscale.h>
#include <libswresample/swresample.h>
#include <dav1d/dav1d.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    int has_video;
    int has_audio;
    int width;
    int height;
    double duration;
    int rate;
    int channels;
    char title[256];
    char artist[256];
    char album[256];
    char video_codec[32];
    char audio_codec[32];
    char format[32];
} pl_info;

typedef struct vnode {
    struct vnode *next;
    AVPacket *pkt;
} vnode;

typedef struct {
    AVFormatContext *fmt;
    AVCodecContext *vdec;
    AVCodecContext *adec;
    Dav1dContext *dav1d;
    Dav1dData pending;
    Dav1dPicture pic;
    int have_pic;
    int vindex;
    int aindex;
    AVRational vtb;
    AVRational atb;
    int64_t start;
    AVPacket *pkt;
    int pkt_ready;
    vnode *vq;
    vnode *vq_tail;
    unsigned vq_n;
    size_t vq_bytes;
    int64_t vq_first_pts;
    int64_t vq_last_pts;
    unsigned vq_drops;
    int vflushed;
    AVFrame *vframe;
    AVFrame *aframe;
    int have_vframe;
    struct SwsContext *sws;
    int sws_cs;
    int sws_full;
    SwrContext *swr;
    AVChannelLayout swr_in;
    int swr_rate;
    int swr_fmt;
    int16_t *pcm;
    int pcm_cap;
    int pcm_frames;
    int out_rate;
    double skip_until;
    int read_eof;
    int veof;
    int aeof;
    double last_vpts;
    double vstep;
    double next_apts;
    int sar_w;
    int sar_h;
    int cs;
    int full;
    int src_fmt;
    int src_w;
    int src_h;
    const uint8_t *src_data[4];
    int src_stride[4];
} pl_media;

static void put_text(char *dst, size_t cap, const char *src) {
    if (!src) {
        dst[0] = 0;
        return;
    }
    snprintf(dst, cap, "%s", src);
}

static void say(char *err, int len, const char *what, int code) {
    char why[128];
    if (code) {
        av_strerror(code, why, sizeof why);
        snprintf(err, len, "%s (%s)", what, why);
    } else {
        snprintf(err, len, "%s", what);
    }
}

static const char *tag(AVFormatContext *fmt, int index, const char *key) {
    AVDictionaryEntry *e = av_dict_get(fmt->metadata, key, NULL, 0);
    if (!e && index >= 0) e = av_dict_get(fmt->streams[index]->metadata, key, NULL, 0);
    return e && e->value[0] ? e->value : NULL;
}

static AVCodecContext *decoder(AVStream *st, int threads, char *err, int len) {
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec) {
        char what[160];
        snprintf(what, sizeof what, "Player can't decode %s %s", avcodec_get_name(st->codecpar->codec_id), st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO ? "video" : "audio");
        say(err, len, what, 0);
        return NULL;
    }
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c) return NULL;
    if (avcodec_parameters_to_context(c, st->codecpar) < 0) {
        avcodec_free_context(&c);
        return NULL;
    }
    c->pkt_timebase = st->time_base;
    if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
        c->thread_count = threads;
        c->thread_type = FF_THREAD_FRAME | FF_THREAD_SLICE;
    }
    int r = avcodec_open2(c, codec, NULL);
    if (r < 0) {
        char what[160];
        snprintf(what, sizeof what, "The %s decoder could not start", codec->name);
        say(err, len, what, r);
        avcodec_free_context(&c);
        return NULL;
    }
    return c;
}

static int start_dav1d(pl_media *m, AVStream *st, int threads, char *err, int len) {
    Dav1dSettings s;
    dav1d_default_settings(&s);
    s.n_threads = threads;
    s.max_frame_delay = threads > 1 ? 2 : 1;
    if (dav1d_open(&m->dav1d, &s) < 0) {
        say(err, len, "The AV1 decoder could not start", 0);
        return -1;
    }
    AVCodecParameters *p = st->codecpar;
    if (p->extradata_size > 4 && (p->extradata[0] & 0x80)) {
        Dav1dData d = {0};
        uint8_t *buf = dav1d_data_create(&d, p->extradata_size - 4);
        if (buf) {
            memcpy(buf, p->extradata + 4, p->extradata_size - 4);
            if (dav1d_send_data(m->dav1d, &d) < 0) dav1d_data_unref(&d);
        }
    }
    return 0;
}

void pl_close(pl_media *m);

static void thread_stacks(void) {
    static int done;
    if (done) return;
    done = 1;
    pthread_attr_t a;
    if (pthread_attr_init(&a)) return;
    if (!pthread_attr_setstacksize(&a, 1 << 20)) pthread_setattr_default_np(&a);
    pthread_attr_destroy(&a);
}

pl_media *pl_open(const char *path, int threads, pl_info *info, char *err, int len) {
    thread_stacks();
    memset(info, 0, sizeof *info);
    err[0] = 0;
    av_log_set_level(AV_LOG_QUIET);
    pl_media *m = calloc(1, sizeof *m);
    if (!m) {
        say(err, len, "Out of memory", 0);
        return NULL;
    }
    m->vindex = -1;
    m->aindex = -1;
    m->last_vpts = -1;
    m->next_apts = -1;
    m->skip_until = -1;
    int r = avformat_open_input(&m->fmt, path, NULL, NULL);
    if (r < 0) {
        say(err, len, r == AVERROR_INVALIDDATA ? "The file isn't a movie or sound file Player understands" : "The file could not be read", r == AVERROR_INVALIDDATA ? 0 : r);
        free(m);
        return NULL;
    }
    r = avformat_find_stream_info(m->fmt, NULL);
    if (r < 0) {
        say(err, len, "The file's contents could not be read", r);
        pl_close(m);
        return NULL;
    }
    m->start = m->fmt->start_time == AV_NOPTS_VALUE ? 0 : m->fmt->start_time;
    for (unsigned i = 0; i < m->fmt->nb_streams; i++) m->fmt->streams[i]->discard = AVDISCARD_ALL;
    int v = av_find_best_stream(m->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (v >= 0 && (m->fmt->streams[v]->disposition & AV_DISPOSITION_ATTACHED_PIC)) v = -1;
    int a = av_find_best_stream(m->fmt, AVMEDIA_TYPE_AUDIO, -1, v, NULL, 0);
    char verr[256] = {0}, aerr[256] = {0};
    if (v >= 0) {
        AVStream *st = m->fmt->streams[v];
        int ok = st->codecpar->codec_id == AV_CODEC_ID_AV1 ? start_dav1d(m, st, threads, verr, sizeof verr) == 0 : (m->vdec = decoder(st, threads, verr, sizeof verr)) != NULL;
        if (ok) {
            m->vindex = v;
            m->vtb = st->time_base;
            st->discard = AVDISCARD_DEFAULT;
            AVRational sar = av_guess_sample_aspect_ratio(m->fmt, st, NULL);
            int w = st->codecpar->width, h = st->codecpar->height;
            if (sar.num > 0 && sar.den > 0 && sar.num != sar.den) w = (int)((int64_t)w * sar.num / sar.den);
            info->has_video = 1;
            info->width = w;
            info->height = h;
            AVRational fr = av_guess_frame_rate(m->fmt, st, NULL);
            m->vstep = fr.num > 0 && fr.den > 0 ? (double)fr.den / fr.num : 1.0 / 25;
            put_text(info->video_codec, sizeof info->video_codec, avcodec_get_name(st->codecpar->codec_id));
        }
    }
    if (a >= 0) {
        AVStream *st = m->fmt->streams[a];
        m->adec = decoder(st, 1, aerr, sizeof aerr);
        if (m->adec) {
            m->aindex = a;
            m->atb = st->time_base;
            st->discard = AVDISCARD_DEFAULT;
            info->has_audio = 1;
            info->rate = m->adec->sample_rate > 0 ? m->adec->sample_rate : 48000;
            info->channels = 2;
            m->out_rate = info->rate;
            put_text(info->audio_codec, sizeof info->audio_codec, avcodec_get_name(st->codecpar->codec_id));
        }
    }
    if (!info->has_video && !info->has_audio) {
        if (verr[0]) snprintf(err, len, "%s", verr);
        else if (aerr[0]) snprintf(err, len, "%s", aerr);
        else say(err, len, "The file has no video or sound Player can play", 0);
        pl_close(m);
        return NULL;
    }
    if (m->fmt->duration != AV_NOPTS_VALUE && m->fmt->duration > 0) info->duration = m->fmt->duration / (double)AV_TIME_BASE;
    put_text(info->title, sizeof info->title, tag(m->fmt, m->aindex, "title"));
    const char *artist = tag(m->fmt, m->aindex, "artist");
    if (!artist) artist = tag(m->fmt, m->aindex, "album_artist");
    put_text(info->artist, sizeof info->artist, artist);
    put_text(info->album, sizeof info->album, tag(m->fmt, m->aindex, "album"));
    put_text(info->format, sizeof info->format, m->fmt->iformat->name);
    char *comma = strchr(info->format, ',');
    if (comma) *comma = 0;
    m->pkt = av_packet_alloc();
    m->vframe = av_frame_alloc();
    m->aframe = av_frame_alloc();
    if (!m->pkt || !m->vframe || !m->aframe) {
        say(err, len, "Out of memory", 0);
        pl_close(m);
        return NULL;
    }
    if (!m->vdec && !m->dav1d) m->veof = 1;
    if (!m->adec) m->aeof = 1;
    return m;
}

static double seconds(int64_t ts, AVRational tb, int64_t start) {
    if (ts == AV_NOPTS_VALUE) return -1;
    return ts * av_q2d(tb) - start / (double)AV_TIME_BASE;
}

static int audio_out(pl_media *m, AVFrame *f, double *pts) {
    int fmt = f->format;
    if (!m->swr || av_channel_layout_compare(&m->swr_in, &f->ch_layout) || m->swr_rate != f->sample_rate || m->swr_fmt != fmt) {
        swr_free(&m->swr);
        av_channel_layout_uninit(&m->swr_in);
        AVChannelLayout stereo;
        av_channel_layout_default(&stereo, 2);
        if (swr_alloc_set_opts2(&m->swr, &stereo, AV_SAMPLE_FMT_S16, m->out_rate, &f->ch_layout, fmt, f->sample_rate, 0, NULL) < 0 || swr_init(m->swr) < 0) {
            swr_free(&m->swr);
            return 0;
        }
        av_channel_layout_copy(&m->swr_in, &f->ch_layout);
        m->swr_rate = f->sample_rate;
        m->swr_fmt = fmt;
    }
    int cap = swr_get_out_samples(m->swr, f->nb_samples) + 32;
    if (cap > m->pcm_cap) {
        int16_t *p = realloc(m->pcm, (size_t)cap * 4);
        if (!p) return 0;
        m->pcm = p;
        m->pcm_cap = cap;
    }
    uint8_t *out[1] = {(uint8_t *)m->pcm};
    int n = swr_convert(m->swr, out, m->pcm_cap, (const uint8_t **)f->extended_data, f->nb_samples);
    if (n <= 0) return 0;
    double t = seconds(f->best_effort_timestamp, m->atb, m->start);
    if (t < 0 && m->next_apts >= 0) t = m->next_apts;
    if (t < 0) t = 0;
    m->next_apts = t + n / (double)m->out_rate;
    if (m->skip_until >= 0) {
        double end = t + n / (double)m->out_rate;
        if (end <= m->skip_until) return 0;
        if (t < m->skip_until) {
            int drop = (int)((m->skip_until - t) * m->out_rate);
            if (drop > n) drop = n;
            memmove(m->pcm, m->pcm + drop * 2, (size_t)(n - drop) * 4);
            n -= drop;
            t = m->skip_until;
        }
    }
    m->pcm_frames = n;
    *pts = t;
    return n > 0;
}

static void drop_picture(pl_media *m) {
    if (m->have_pic) {
        dav1d_picture_unref(&m->pic);
        m->have_pic = 0;
    }
    if (m->have_vframe) {
        av_frame_unref(m->vframe);
        m->have_vframe = 0;
    }
}

static int video_pts_ok(pl_media *m, double *t) {
    if (*t < 0) *t = m->last_vpts >= 0 ? m->last_vpts + m->vstep : 0;
    m->last_vpts = *t;
    return !(m->skip_until >= 0 && *t + m->vstep * 0.5 < m->skip_until);
}

static int take_video(pl_media *m, double *pts) {
    if (m->vdec) {
        int r = avcodec_receive_frame(m->vdec, m->vframe);
        if (r == AVERROR_EOF) {
            m->veof = 1;
            return 0;
        }
        if (r < 0) return 0;
        m->have_vframe = 1;
        double t = seconds(m->vframe->best_effort_timestamp, m->vtb, m->start);
        if (!video_pts_ok(m, &t)) {
            drop_picture(m);
            return -1;
        }
        AVFrame *f = m->vframe;
        m->src_fmt = f->format;
        m->src_w = f->width;
        m->src_h = f->height;
        for (int i = 0; i < 4; i++) {
            m->src_data[i] = f->data[i];
            m->src_stride[i] = f->linesize[i];
        }
        m->cs = f->colorspace;
        m->full = f->color_range == AVCOL_RANGE_JPEG;
        *pts = t;
        return 1;
    }
    if (m->dav1d) {
        int idle = 0;
        for (;;) {
            if (m->pending.sz) {
                int s = dav1d_send_data(m->dav1d, &m->pending);
                if (s < 0 && s != DAV1D_ERR(EAGAIN)) dav1d_data_unref(&m->pending);
            }
            int r = dav1d_get_picture(m->dav1d, &m->pic);
            if (r == 0) break;
            if (r != DAV1D_ERR(EAGAIN)) return 0;
            if (m->pending.sz) continue;
            /* The end of the file is not the end of the film: packets may still wait in the queue. */
            if (!m->read_eof || m->vq) return 0;
            if (++idle > 1) {
                m->veof = 1;
                return 0;
            }
        }
        m->have_pic = 1;
        double t = seconds(m->pic.m.timestamp, m->vtb, m->start);
        if (!video_pts_ok(m, &t)) {
            drop_picture(m);
            return -1;
        }
        Dav1dPictureParameters *p = &m->pic.p;
        int hbd = p->bpc > 8;
        switch (p->layout) {
        case DAV1D_PIXEL_LAYOUT_I400: m->src_fmt = hbd ? AV_PIX_FMT_GRAY10LE : AV_PIX_FMT_GRAY8; break;
        case DAV1D_PIXEL_LAYOUT_I422: m->src_fmt = hbd ? AV_PIX_FMT_YUV422P10LE : AV_PIX_FMT_YUV422P; break;
        case DAV1D_PIXEL_LAYOUT_I444: m->src_fmt = hbd ? AV_PIX_FMT_YUV444P10LE : AV_PIX_FMT_YUV444P; break;
        default: m->src_fmt = hbd ? AV_PIX_FMT_YUV420P10LE : AV_PIX_FMT_YUV420P; break;
        }
        m->src_w = p->w;
        m->src_h = p->h;
        m->src_data[0] = m->pic.data[0];
        m->src_data[1] = m->pic.data[1];
        m->src_data[2] = m->pic.data[2];
        m->src_data[3] = NULL;
        m->src_stride[0] = (int)m->pic.stride[0];
        m->src_stride[1] = (int)m->pic.stride[1];
        m->src_stride[2] = (int)m->pic.stride[1];
        m->src_stride[3] = 0;
        m->cs = m->pic.seq_hdr && m->pic.seq_hdr->mtrx == DAV1D_MC_BT709 ? AVCOL_SPC_BT709 : AVCOL_SPC_UNSPECIFIED;
        m->full = m->pic.seq_hdr && m->pic.seq_hdr->color_range;
        *pts = t;
        return 1;
    }
    return 0;
}

static int take_audio(pl_media *m, double *pts) {
    if (!m->adec) return 0;
    int r = avcodec_receive_frame(m->adec, m->aframe);
    if (r == AVERROR_EOF) {
        m->aeof = 1;
        return 0;
    }
    if (r < 0) return 0;
    int got = audio_out(m, m->aframe, pts);
    av_frame_unref(m->aframe);
    return got ? 1 : -1;
}

/* Picture packets wait here while the demuxer runs ahead to the next sound packet. Only references
   are held, at most three seconds or 24 MiB of them. Pictures are always taken from this queue
   first; the file is read for a picture only when the queue is empty. */
#define VFIFO_BYTES (24u << 20)
#define VFIFO_SECS 3.0

static void vfifo_drop_head(pl_media *m) {
    vnode *n = m->vq;
    if (!n) return;
    m->vq = n->next;
    if (!m->vq) {
        m->vq_tail = NULL;
        m->vq_first_pts = m->vq_last_pts = AV_NOPTS_VALUE;
    } else {
        int64_t p = m->vq->pkt->pts != AV_NOPTS_VALUE ? m->vq->pkt->pts : m->vq->pkt->dts;
        m->vq_first_pts = p;
    }
    m->vq_bytes -= n->pkt->size;
    if (m->vq_bytes > (size_t)-1 / 2) m->vq_bytes = 0;   /* the counter went below zero */
    m->vq_n--;
    av_packet_free(&n->pkt);
    free(n);
}

static void vfifo_clear(pl_media *m) {
    while (m->vq) vfifo_drop_head(m);
    m->vq_first_pts = m->vq_last_pts = AV_NOPTS_VALUE;
    if (m->pkt_ready) {
        av_packet_unref(m->pkt);
        m->pkt_ready = 0;
    }
}

static int vfifo_full(pl_media *m) {
    if (m->vq_bytes >= VFIFO_BYTES) return 1;
    if (m->vq_first_pts != AV_NOPTS_VALUE && m->vq_last_pts != AV_NOPTS_VALUE) {
        double span = (double)(m->vq_last_pts - m->vq_first_pts) * av_q2d(m->vtb);
        if (span >= VFIFO_SECS) return 1;
    }
    return 0;
}

static void vfifo_push(pl_media *m) {
    vnode *n = calloc(1, sizeof *n);
    if (!n) {
        av_packet_unref(m->pkt);
        m->pkt_ready = 0;
        return;
    }
    n->pkt = av_packet_alloc();
    if (!n->pkt) {
        free(n);
        av_packet_unref(m->pkt);
        m->pkt_ready = 0;
        return;
    }
    av_packet_move_ref(n->pkt, m->pkt);
    if (m->vq_tail) m->vq_tail->next = n;
    else m->vq = n;
    m->vq_tail = n;
    m->vq_n++;
    m->vq_bytes += n->pkt->size;
    int64_t p = n->pkt->pts != AV_NOPTS_VALUE ? n->pkt->pts : n->pkt->dts;
    if (m->vq_first_pts == AV_NOPTS_VALUE) m->vq_first_pts = p;
    if (p != AV_NOPTS_VALUE) m->vq_last_pts = p;
    m->pkt_ready = 0;
}

/* Hands held packets to the picture decoder while it takes them, and says how many went in. One it
   refuses stays at the head, so the order is kept. dav1d gets one at a time, when the last is gone. */
static int vfifo_pump(pl_media *m) {
    int n = 0;
    while (m->vq) {
        vnode *h = m->vq;
        if (m->vdec) {
            int r = avcodec_send_packet(m->vdec, h->pkt);
            if (r == AVERROR(EAGAIN)) break;
            vfifo_drop_head(m);
            if (r < 0) m->vq_drops++;
            n++;
            continue;
        }
        if (!m->dav1d || m->pending.sz) break;
        uint8_t *buf = dav1d_data_create(&m->pending, h->pkt->size);
        if (buf) {
            memcpy(buf, h->pkt->data, h->pkt->size);
            m->pending.m.timestamp = h->pkt->pts != AV_NOPTS_VALUE ? h->pkt->pts : h->pkt->dts;
        } else {
            m->vq_drops++;
        }
        vfifo_drop_head(m);
        n++;
        if (buf) break;
    }
    return n;
}

/* The packet av_read_frame left behind when its decoder was not accepting one.
   Returns 1 when it went in, 0 when the decoder is still full. */
static int feed_held(pl_media *m) {
    if (!m->pkt_ready) return -1;
    if (m->pkt->stream_index == m->vindex && (m->vdec || m->dav1d)) {
        vfifo_push(m);
        return 1;
    }
    if (m->pkt->stream_index == m->aindex && m->adec) {
        if (avcodec_send_packet(m->adec, m->pkt) == AVERROR(EAGAIN)) return 0;
    }
    av_packet_unref(m->pkt);
    m->pkt_ready = 0;
    return 1;
}

/* One packet from the file: sound goes to its decoder at once, pictures are put
   on the queue. Returns 1 on a packet, 0 when the queue is at its limit, -1 at
   the end of the file. */
static int demux_one(pl_media *m) {
    if (m->read_eof) return -1;
    if (vfifo_full(m)) return 0;
    int r = av_read_frame(m->fmt, m->pkt);
    if (r < 0) {
        m->read_eof = 1;
        /* Sound is flushed here and now. The picture decoder is not: the queue in
           front of it still holds the end of the film, and flushing before those
           packets are sent would silently lose the last seconds of it. pl_step
           empties the queue and then flushes, once. */
        if (m->adec) avcodec_send_packet(m->adec, NULL);
        return -1;
    }
    int v = m->pkt->stream_index == m->vindex && (m->vdec || m->dav1d);
    int a = m->pkt->stream_index == m->aindex && m->adec;
    if (v) {
        vfifo_push(m);
        return 1;
    }
    if (a && avcodec_send_packet(m->adec, m->pkt) == AVERROR(EAGAIN)) {
        m->pkt_ready = 1;        /* the sound decoder is full; it stays here */
        return 1;
    }
    av_packet_unref(m->pkt);
    return 1;
}

/* One item out of the file. want_audio asks for sound and nothing else: the demuxer runs forward
   and the picture packets met on the way are queued, so the next sound never waits behind a
   picture. 1 is a picture ready for pl_video, 2 sound ready for pl_audio, 0 no sound can be had
   before pictures are taken, -1 the end, -2 no progress after too many turns. */
int pl_step(pl_media *m, int want_audio, double *pts) {
    if (!want_audio) drop_picture(m);
    for (int spins = 0; spins < 200000; spins++) {
        if (!want_audio) {
            int fed = vfifo_pump(m);
            int r = take_video(m, pts);
            if (r > 0) return 1;
            if (r < 0) continue;
            if (m->vq) {
                /* The queue comes before the file. A decoder that takes nothing and gives nothing
                   is broken: one packet is given up, and the film goes on. */
                if (!fed) {
                    vfifo_drop_head(m);
                    m->vq_drops++;
                }
                continue;
            }
        }
        int r = take_audio(m, pts);
        if (r > 0) return 2;
        if (r < 0) continue;
        if (feed_held(m) == 0) continue;
        if (demux_one(m) > 0) continue;
        if (!m->read_eof) return 0;             /* the picture queue is full */
        if (want_audio) {
            if (m->aeof) return 0;              /* no sound is left, pictures may be */
            continue;
        }
        if (m->vdec && !m->vflushed && !m->veof) {
            avcodec_send_packet(m->vdec, NULL); /* the queue is empty here: the film's last pictures */
            m->vflushed = 1;
            continue;
        }
        if ((m->veof || (!m->vdec && !m->dav1d)) && m->aeof) return -1;
    }
    return -2;
}

/* While the machine is behind, pictures nobody refers to are not filtered. They are still decoded
   and shown: skipping them as well was measured, and it took a third of the pictures away. */
void pl_discard(pl_media *m, int on) {
    if (!m->vdec) return;        /* dav1d has no discard knob; skipping is done above */
    m->vdec->skip_loop_filter = on ? AVDISCARD_NONREF : AVDISCARD_DEFAULT;
}

int pl_audio(pl_media *m, const int16_t **pcm) {
    *pcm = m->pcm;
    return m->pcm_frames;
}


double pl_frame_step(pl_media *m) {
    return m->vstep > 0 ? m->vstep : 0.04;
}

int pl_video(pl_media *m, uint32_t *dst, int dw, int dh, int stride) {
    if (!m->have_pic && !m->have_vframe) return -1;
    int flags = (int64_t)dw * dh >= 1200000 ? SWS_FAST_BILINEAR : SWS_BILINEAR;
    struct SwsContext *s = sws_getCachedContext(m->sws, m->src_w, m->src_h, m->src_fmt, dw, dh, AV_PIX_FMT_BGRA, flags, NULL, NULL, NULL);
    if (!s) return -1;
    int cs = m->cs == AVCOL_SPC_BT709 || (m->cs == AVCOL_SPC_UNSPECIFIED && m->src_h >= 720) ? SWS_CS_ITU709 : SWS_CS_DEFAULT;
    if (s != m->sws || cs != m->sws_cs || m->full != m->sws_full) {
        sws_setColorspaceDetails(s, sws_getCoefficients(cs), m->full, sws_getCoefficients(SWS_CS_DEFAULT), 1, 0, 1 << 16, 1 << 16);
        m->sws = s;
        m->sws_cs = cs;
        m->sws_full = m->full;
    }
    uint8_t *out[4] = {(uint8_t *)dst, NULL, NULL, NULL};
    int lines[4] = {stride * 4, 0, 0, 0};
    return sws_scale(s, m->src_data, m->src_stride, 0, m->src_h, out, lines) > 0 ? 0 : -1;
}

int pl_seek(pl_media *m, double t) {
    drop_picture(m);
    if (t < 0) t = 0;
    int64_t ts = (int64_t)(t * AV_TIME_BASE) + m->start;
    int r = avformat_seek_file(m->fmt, -1, INT64_MIN, ts, ts, 0);
    if (r < 0) r = av_seek_frame(m->fmt, -1, ts, AVSEEK_FLAG_BACKWARD);
    if (r < 0) return r;
    if (m->vdec) avcodec_flush_buffers(m->vdec);
    if (m->adec) avcodec_flush_buffers(m->adec);
    if (m->dav1d) {
        if (m->pending.sz) dav1d_data_unref(&m->pending);
        dav1d_flush(m->dav1d);
    }
    if (m->swr) swr_free(&m->swr);
    vfifo_clear(m);
    m->vflushed = 0;
    m->read_eof = 0;
    m->veof = !m->vdec && !m->dav1d;
    m->aeof = !m->adec;
    m->last_vpts = -1;
    m->next_apts = -1;
    m->skip_until = t;
    return 0;
}

void pl_close(pl_media *m) {
    if (!m) return;
    drop_picture(m);
    vfifo_clear(m);
    if (m->dav1d) {
        if (m->pending.sz) dav1d_data_unref(&m->pending);
        dav1d_close(&m->dav1d);
    }
    avcodec_free_context(&m->vdec);
    avcodec_free_context(&m->adec);
    av_packet_free(&m->pkt);
    av_frame_free(&m->vframe);
    av_frame_free(&m->aframe);
    sws_freeContext(m->sws);
    swr_free(&m->swr);
    av_channel_layout_uninit(&m->swr_in);
    free(m->pcm);
    avformat_close_input(&m->fmt);
    free(m);
}
