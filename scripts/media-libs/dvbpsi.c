#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <dvbpsi/dvbpsi.h>
#include <dvbpsi/descriptor.h>
#include <dvbpsi/pat.h>
#include <dvbpsi/pmt.h>
#include <dvbpsi/psi.h>

static int program = -1, pmt_pid = -1, streams;
static char list[256];

static void message(dvbpsi_t *h, const dvbpsi_msg_level_t level, const char *msg) {
    (void)h;
    if (level == DVBPSI_MSG_ERROR) fprintf(stderr, "dvbpsi: %s\n", msg);
}

static void pat(void *data, dvbpsi_pat_t *p) {
    (void)data;
    for (dvbpsi_pat_program_t *prog = p->p_first_program; prog; prog = prog->p_next)
        if (prog->i_number != 0 && program < 0) {
            program = prog->i_number;
            pmt_pid = prog->i_pid;
        }
    dvbpsi_pat_delete(p);
}

static void pmt(void *data, dvbpsi_pmt_t *p) {
    (void)data;
    int at = 0;
    streams = 0;
    for (dvbpsi_pmt_es_t *es = p->p_first_es; es; es = es->p_next) {
        streams++;
        at += snprintf(list + at, sizeof list - at, "%s0x%02x@%d", at ? "," : "", es->i_type, es->i_pid);
    }
    dvbpsi_pmt_delete(p);
}

int main(int argc, char **argv) {
    FILE *f = fopen(argc > 1 ? argv[1] : "/usr/share/media-test/clip.ts", "rb");
    if (!f) return 1;
    dvbpsi_t *hpat = dvbpsi_new(message, DVBPSI_MSG_ERROR), *hpmt = NULL;
    dvbpsi_pat_attach(hpat, pat, NULL);
    uint8_t ts[188];
    int packets = 0;
    while (fread(ts, 1, 188, f) == 188) {
        if (ts[0] != 0x47) {
            printf("lost sync\n");
            return 1;
        }
        packets++;
        int pid = (ts[1] & 0x1f) << 8 | ts[2];
        if (pid == 0) dvbpsi_packet_push(hpat, ts);
        if (pmt_pid >= 0 && !hpmt) {
            hpmt = dvbpsi_new(message, DVBPSI_MSG_ERROR);
            dvbpsi_pmt_attach(hpmt, (uint16_t)program, pmt, NULL);
        }
        if (hpmt && pid == pmt_pid) dvbpsi_packet_push(hpmt, ts);
    }
    printf("ts packets %d program %d pmt %d streams %d %s\n", packets, program, pmt_pid, streams, list);
    return program > 0 && streams > 0 ? 0 : 1;
}
