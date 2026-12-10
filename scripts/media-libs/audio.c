#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <FLAC/stream_decoder.h>
#include <FLAC/stream_encoder.h>
#include <mpg123.h>
#include <ogg/ogg.h>
#include <opus/opus.h>
#include <samplerate.h>
#include <vorbis/vorbisenc.h>
#include <vorbis/vorbisfile.h>

#define RATE 48000
#define N RATE

static float tone[N];
static short tone16[N];
static int failures;

static double goertzel(const float *s, int n, double rate, double freq) {
    double k = 2.0 * cos(2.0 * M_PI * freq / rate), a = 0, b = 0;
    for (int i = 0; i < n; i++) {
        double c = s[i] + k * a - b;
        b = a;
        a = c;
    }
    return a * a + b * b - k * a * b;
}

static int is_tone(const float *s, int n, double rate) {
    double t = goertzel(s, n, rate, 440), o = goertzel(s, n, rate, 1000), p = goertzel(s, n, rate, 2500);
    return t > 100 * o && t > 100 * p;
}

static void report(const char *codec, int ok, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    printf("%s %s ", codec, ok ? "ok" : "FAILED");
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
    if (!ok) failures++;
}

struct buf {
    unsigned char *data;
    size_t len, cap, pos;
};

static void put(struct buf *b, const void *p, size_t n) {
    if (b->len + n > b->cap) {
        b->cap = (b->len + n) * 2;
        b->data = realloc(b->data, b->cap);
    }
    memcpy(b->data + b->len, p, n);
    b->len += n;
}

static size_t mem_read(void *ptr, size_t size, size_t n, void *src) {
    struct buf *b = src;
    size_t want = size * n, left = b->len - b->pos;
    if (want > left) want = left;
    memcpy(ptr, b->data + b->pos, want);
    b->pos += want;
    return size ? want / size : 0;
}

static void vorbis(void) {
    vorbis_info vi;
    vorbis_comment vc;
    vorbis_dsp_state vd;
    vorbis_block vb;
    ogg_stream_state os;
    ogg_page og;
    ogg_packet op, hdr, hdr_comm, hdr_code;
    struct buf out = {0};
    vorbis_info_init(&vi);
    if (vorbis_encode_init_vbr(&vi, 1, RATE, 0.4f) != 0) {
        report("vorbis", 0, "encoder init");
        return;
    }
    vorbis_comment_init(&vc);
    vorbis_comment_add_tag(&vc, "TITLE", "Bramble tone");
    vorbis_analysis_init(&vd, &vi);
    vorbis_block_init(&vd, &vb);
    ogg_stream_init(&os, 1);
    vorbis_analysis_headerout(&vd, &vc, &hdr, &hdr_comm, &hdr_code);
    ogg_stream_packetin(&os, &hdr);
    ogg_stream_packetin(&os, &hdr_comm);
    ogg_stream_packetin(&os, &hdr_code);
    while (ogg_stream_flush(&os, &og)) {
        put(&out, og.header, og.header_len);
        put(&out, og.body, og.body_len);
    }
    for (int at = 0;; at += 1024) {
        int n = at >= N ? 0 : N - at < 1024 ? N - at : 1024;
        if (n > 0) {
            float **in = vorbis_analysis_buffer(&vd, n);
            memcpy(in[0], tone + at, n * sizeof(float));
        }
        vorbis_analysis_wrote(&vd, n);
        while (vorbis_analysis_blockout(&vd, &vb) == 1) {
            vorbis_analysis(&vb, NULL);
            vorbis_bitrate_addblock(&vb);
            while (vorbis_bitrate_flushpacket(&vd, &op)) {
                ogg_stream_packetin(&os, &op);
                while (ogg_stream_pageout(&os, &og)) {
                    put(&out, og.header, og.header_len);
                    put(&out, og.body, og.body_len);
                }
            }
        }
        if (n == 0) break;
    }
    while (ogg_stream_flush(&os, &og)) {
        put(&out, og.header, og.header_len);
        put(&out, og.body, og.body_len);
    }
    ogg_stream_clear(&os);
    vorbis_block_clear(&vb);
    vorbis_dsp_clear(&vd);
    vorbis_comment_clear(&vc);
    vorbis_info_clear(&vi);

    OggVorbis_File vf;
    ov_callbacks cb = {mem_read, NULL, NULL, NULL};
    if (ov_open_callbacks(&out, &vf, NULL, 0, cb) != 0) {
        report("vorbis", 0, "decoder could not open %zu bytes", out.len);
        return;
    }
    static float dec[N * 2];
    int got = 0, section;
    for (;;) {
        float **pcm;
        long n = ov_read_float(&vf, &pcm, 4096, &section);
        if (n <= 0) break;
        for (long i = 0; i < n && got < N * 2; i++) dec[got++] = pcm[0][i];
    }
    char *title = vorbis_comment_query(ov_comment(&vf, -1), "TITLE", 0);
    double err = 0, sig = 0;
    for (int i = 0; i < got && i < N; i++) {
        err += (dec[i] - tone[i]) * (dec[i] - tone[i]);
        sig += tone[i] * tone[i];
    }
    double snr = 10 * log10(sig / (err + 1e-12));
    report("vorbis", got == N && is_tone(dec, got, RATE) && snr > 15 && title && !strcmp(title, "Bramble tone"),
           "ogg bytes %zu samples %d snr %.0f dB title \"%s\"", out.len, got, snr, title ? title : "");
    ov_clear(&vf);
    free(out.data);
}

static void opus(void) {
    int err;
    OpusEncoder *enc = opus_encoder_create(RATE, 1, OPUS_APPLICATION_AUDIO, &err);
    OpusDecoder *dec = opus_decoder_create(RATE, 1, &err);
    if (!enc || !dec) {
        report("opus", 0, "create failed");
        return;
    }
    opus_encoder_ctl(enc, OPUS_SET_BITRATE(64000));
    static float out[N];
    unsigned char packet[1500];
    int bytes = 0, got = 0, frame = RATE / 50;
    for (int at = 0; at + frame <= N; at += frame) {
        int n = opus_encode_float(enc, tone + at, frame, packet, sizeof packet);
        if (n < 0) break;
        bytes += n;
        int d = opus_decode_float(dec, packet, n, out + got, frame, 0);
        if (d > 0) got += d;
    }
    report("opus", got == N && is_tone(out, got, RATE), "%s packets %d bytes samples %d", opus_get_version_string(), bytes, got);
    opus_encoder_destroy(enc);
    opus_decoder_destroy(dec);
}

static FLAC__StreamEncoderWriteStatus flac_write(const FLAC__StreamEncoder *e, const FLAC__byte data[], size_t n, uint32_t s, uint32_t f, void *c) {
    (void)e, (void)s, (void)f;
    put(c, data, n);
    return FLAC__STREAM_ENCODER_WRITE_STATUS_OK;
}

static FLAC__StreamDecoderReadStatus flac_read(const FLAC__StreamDecoder *d, FLAC__byte data[], size_t *n, void *c) {
    (void)d;
    *n = mem_read(data, 1, *n, c);
    return *n ? FLAC__STREAM_DECODER_READ_STATUS_CONTINUE : FLAC__STREAM_DECODER_READ_STATUS_END_OF_STREAM;
}

static short flac_out[N];
static int flac_got;

static FLAC__StreamDecoderWriteStatus flac_frame(const FLAC__StreamDecoder *d, const FLAC__Frame *frame, const FLAC__int32 *const buffer[], void *c) {
    (void)d, (void)c;
    for (unsigned i = 0; i < frame->header.blocksize && flac_got < N; i++) flac_out[flac_got++] = (short)buffer[0][i];
    return FLAC__STREAM_DECODER_WRITE_STATUS_CONTINUE;
}

static void flac_error(const FLAC__StreamDecoder *d, FLAC__StreamDecoderErrorStatus s, void *c) {
    (void)d, (void)s, (void)c;
}

static void flac(void) {
    struct buf out = {0};
    FLAC__StreamEncoder *e = FLAC__stream_encoder_new();
    FLAC__stream_encoder_set_channels(e, 1);
    FLAC__stream_encoder_set_bits_per_sample(e, 16);
    FLAC__stream_encoder_set_sample_rate(e, RATE);
    FLAC__stream_encoder_set_compression_level(e, 5);
    if (FLAC__stream_encoder_init_stream(e, flac_write, NULL, NULL, NULL, &out) != FLAC__STREAM_ENCODER_INIT_STATUS_OK) {
        report("flac", 0, "encoder init");
        return;
    }
    static FLAC__int32 in[N];
    for (int i = 0; i < N; i++) in[i] = tone16[i];
    const FLAC__int32 *chan[1] = {in};
    int ok = FLAC__stream_encoder_process(e, chan, N) && FLAC__stream_encoder_finish(e);
    FLAC__stream_encoder_delete(e);
    FLAC__StreamDecoder *d = FLAC__stream_decoder_new();
    if (!ok || FLAC__stream_decoder_init_stream(d, flac_read, NULL, NULL, NULL, NULL, flac_frame, NULL, flac_error, &out) != FLAC__STREAM_DECODER_INIT_STATUS_OK) {
        report("flac", 0, "decoder init");
        return;
    }
    FLAC__stream_decoder_process_until_end_of_stream(d);
    FLAC__stream_decoder_delete(d);
    int same = flac_got == N && memcmp(flac_out, tone16, sizeof tone16) == 0;
    report("flac", same, "%s bytes %zu of %zu, decoded %d samples, %s", FLAC__VERSION_STRING, out.len, sizeof tone16, flac_got, same ? "identical" : "different");
    free(out.data);
}

static void mp3(const char *path) {
    mpg123_handle *h = mpg123_new(NULL, NULL);
    long rate;
    int channels, enc;
    if (!h || mpg123_open(h, path) != MPG123_OK || mpg123_getformat(h, &rate, &channels, &enc) != MPG123_OK) {
        report("mpg123", 0, "cannot open %s", path);
        return;
    }
    mpg123_format_none(h);
    mpg123_format(h, rate, channels, MPG123_ENC_SIGNED_16);
    static short pcm[N * 4];
    size_t done, total = 0;
    while (total < sizeof pcm) {
        int r = mpg123_read(h, (unsigned char *)pcm + total, sizeof pcm - total, &done);
        total += done;
        if (r != MPG123_OK) break;
    }
    int n = (int)(total / 2 / channels);
    static float f[N * 4];
    for (int i = 0; i < n; i++) f[i] = pcm[i * channels] / 32768.0f;
    report("mpg123", n > 40000 && is_tone(f, n, rate), "decoder %s rate %ld channels %d samples %d", mpg123_current_decoder(h), rate, channels, n);
    mpg123_close(h);
    mpg123_delete(h);
}

static void resample(void) {
    static float out[N];
    SRC_DATA d = {.data_in = tone, .data_out = out, .input_frames = N, .output_frames = N, .src_ratio = 44100.0 / RATE};
    int r = src_simple(&d, SRC_SINC_MEDIUM_QUALITY, 1);
    report("samplerate", r == 0 && d.output_frames_gen > 43000 && is_tone(out, (int)d.output_frames_gen, 44100), "48000 to 44100 Hz, %ld frames out", d.output_frames_gen);
}

int main(int argc, char **argv) {
    for (int i = 0; i < N; i++) {
        tone[i] = 0.5f * (float)sin(2 * M_PI * 440 * i / RATE);
        tone16[i] = (short)lrintf(tone[i] * 32767);
    }
    vorbis();
    opus();
    flac();
    mp3(argc > 1 ? argv[1] : "/usr/share/media-test/tone.mp3");
    resample();
    printf("audio failures %d\n", failures);
    return failures ? 1 : 0;
}
