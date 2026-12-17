// SSE and x87 state across threads, cores and signals on the Wyse.
//
// Every worker thread puts a different known 128-bit value in each of the
// 16 XMM registers, sets a non-default MXCSR and a non-default x87 control
// word, then sleeps on a futex. On the way back from every sleep (and from
// every signal, affinity move and sched_yield) all 16 vectors and both
// control words are read back and compared. A handler that runs and returns
// must leave the interrupted thread's registers as they were, and a thread
// that is switched out and back in (on the same core or another) must see
// its own state again.
//
// Also: a new thread inherits its creator's MXCSR and x87 control word, and
// a signal taken in main leaves main's MXCSR alone (the frame the kernel
// builds must carry the task's own MXCSR, not the reset value).
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define THREADS 6
#define ROUNDS 400
#define CV_DEFAULT 0x1F80u
#define CV_TST 0x9FC0u // FTZ and DAZ on, all exceptions masked
#define CW_DEFAULT 0x037Fu
#define CW_TST 0x0F7Fu // x87 round toward zero

// The control bits of MXCSR: the six exception masks, DAZ, the rounding
// mode and FTZ (bits 6..15). The flags (bits 0..5) are left out: code that
// runs between the set and the read may raise one.
#define MXCSR_CTL 0xFFC0u
// The x87 control word's control bits: precision, rounding and the four masks.
#define CW_CTL 0x0F3Fu

static int failures;

static void check(int good, const char *what) {
    printf("%s %s\n", good ? "ok" : "FAIL", what);
    if (!good) failures++;
}

// What the asm below reads and writes. Offsets are fixed because the asm
// addresses them; the static asserts keep the C and the asm in step.
struct state {
    unsigned char want[256]; // 0: 16 x 16 expected bytes
    unsigned char got[256];  // 256: the 16 vectors read back after the sleep
    unsigned int mxcsr_want; // 512
    unsigned int mxcsr_got;  // 516
    unsigned int val;        // 520: futex expected word
    unsigned int pad0;       // 524
    void *uaddr;             // 528: futex word
    void *ts;                // 536: timeout for FUTEX_WAIT
    unsigned short cw_want;  // 544: the x87 control word to load
    unsigned short cw_got;   // 546: the x87 control word read back
    unsigned int pad1;       // 548
    unsigned long pad2;      // 552
};
_Static_assert(sizeof(struct state) == 560, "state layout");
_Static_assert(__builtin_offsetof(struct state, got) == 256, "got offset");
_Static_assert(__builtin_offsetof(struct state, mxcsr_want) == 512, "mxcsr offset");
_Static_assert(__builtin_offsetof(struct state, uaddr) == 528, "uaddr offset");
_Static_assert(__builtin_offsetof(struct state, cw_want) == 544, "cw offset");

// fpu_sleep_check(state): reset the x87 unit, load all 16 vectors from
// state->want, load MXCSR and the x87 control word, then FUTEX_WAIT on the
// word with a timeout. On return store the vectors to state->got and both
// words to state->mxcsr_got / state->cw_got.
void fpu_sleep_check(struct state *st);
__asm__(
    ".text\n"
    ".globl fpu_sleep_check\n"
    ".type fpu_sleep_check, @function\n"
    "fpu_sleep_check:\n"
    "  pushq %rbx\n"
    "  movq %rdi, %rbx\n"
    "  fninit\n"
    "  movdqu 0(%rbx), %xmm0\n"
    "  movdqu 16(%rbx), %xmm1\n"
    "  movdqu 32(%rbx), %xmm2\n"
    "  movdqu 48(%rbx), %xmm3\n"
    "  movdqu 64(%rbx), %xmm4\n"
    "  movdqu 80(%rbx), %xmm5\n"
    "  movdqu 96(%rbx), %xmm6\n"
    "  movdqu 112(%rbx), %xmm7\n"
    "  movdqu 128(%rbx), %xmm8\n"
    "  movdqu 144(%rbx), %xmm9\n"
    "  movdqu 160(%rbx), %xmm10\n"
    "  movdqu 176(%rbx), %xmm11\n"
    "  movdqu 192(%rbx), %xmm12\n"
    "  movdqu 208(%rbx), %xmm13\n"
    "  movdqu 224(%rbx), %xmm14\n"
    "  movdqu 240(%rbx), %xmm15\n"
    "  ldmxcsr 512(%rbx)\n"
    "  fldcw 544(%rbx)\n"
    // futex(uaddr, FUTEX_WAIT, val, timeout, NULL, 0): syscall 202
    "  movq 528(%rbx), %rdi\n"
    "  xorl %esi, %esi\n"
    "  movl 520(%rbx), %edx\n"
    "  movq 536(%rbx), %r10\n"
    "  xorl %r8d, %r8d\n"
    "  xorl %r9d, %r9d\n"
    "  movl $202, %eax\n"
    "  syscall\n"
    "  stmxcsr 516(%rbx)\n"
    "  fnstcw 546(%rbx)\n"
    "  movdqu %xmm0, 256(%rbx)\n"
    "  movdqu %xmm1, 272(%rbx)\n"
    "  movdqu %xmm2, 288(%rbx)\n"
    "  movdqu %xmm3, 304(%rbx)\n"
    "  movdqu %xmm4, 320(%rbx)\n"
    "  movdqu %xmm5, 336(%rbx)\n"
    "  movdqu %xmm6, 352(%rbx)\n"
    "  movdqu %xmm7, 368(%rbx)\n"
    "  movdqu %xmm8, 384(%rbx)\n"
    "  movdqu %xmm9, 400(%rbx)\n"
    "  movdqu %xmm10, 416(%rbx)\n"
    "  movdqu %xmm11, 432(%rbx)\n"
    "  movdqu %xmm12, 448(%rbx)\n"
    "  movdqu %xmm13, 464(%rbx)\n"
    "  movdqu %xmm14, 480(%rbx)\n"
    "  movdqu %xmm15, 496(%rbx)\n"
    "  popq %rbx\n"
    "  ret\n"
    ".size fpu_sleep_check, .-fpu_sleep_check\n");

static void handler(int sig) { (void)sig; }

static void set_mxcsr(unsigned int v) { __asm__ volatile("ldmxcsr %0" ::"m"(v)); }

static unsigned int get_mxcsr(void) {
    unsigned int v;
    __asm__ volatile("stmxcsr %0" : "=m"(v));
    return v;
}

static void set_cw(unsigned short v) { __asm__ volatile("fldcw %0" ::"m"(v)); }

static unsigned short get_cw(void) {
    unsigned short v;
    __asm__ volatile("fnstcw %0" : "=m"(v));
    return v;
}

struct worker {
    int index;
    int cpu_first;
    int moves;
    int sleeps;
    int bad_xmm;
    int bad_mxcsr;
    int bad_cw;
    int first_xmm_bad; // which register mismatched first, -1 for none
    atomic_int *go;
};

static struct timespec ts = {0, 2 * 1000 * 1000}; // 2 ms

static void *worker_main(void *arg) {
    struct worker *w = arg;
    unsigned char futex_word[64] __attribute__((aligned(16)));
    memset(futex_word, 0, sizeof futex_word);
    struct state st;
    memset(&st, 0, sizeof st);
    for (int r = 0; r < 16; r++)
        for (int j = 0; j < 16; j++)
            st.want[r * 16 + j] = (unsigned char)(0x11 * (r + 1) + 0x40 * w->index + 0xA0 + j);
    st.mxcsr_want = CV_TST;
    st.cw_want = CW_TST;
    st.uaddr = futex_word;
    st.ts = &ts;
    st.val = 0;
    // First pin, then move around: the first round runs on cpu_first.
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(w->cpu_first, &set);
    sched_setaffinity(0, sizeof set, &set);
    int last_cpu = sched_getcpu();
    atomic_fetch_add(w->go, 1);
    for (int i = 0; i < ROUNDS; i++) {
        fpu_sleep_check(&st);
        w->sleeps++;
        // The vectors the asm read back after the sleep against what it loaded.
        for (int r = 0; r < 16; r++) {
            if (memcmp(st.got + r * 16, st.want + r * 16, 16) != 0) {
                if (w->bad_xmm++ == 0) w->first_xmm_bad = r;
            }
        }
        if ((st.mxcsr_got & MXCSR_CTL) != (CV_TST & MXCSR_CTL)) w->bad_mxcsr++;
        if ((st.cw_got & CW_CTL) != (CW_TST & CW_CTL)) w->bad_cw++;
        // Move the thread to another core every few rounds: the kernel then
        // resumes it on a core that has to load the FPU from its image.
        if (i % 16 == 15) {
            CPU_ZERO(&set);
            CPU_SET((w->cpu_first + 1 + (i / 16)) % 4, &set);
            sched_setaffinity(0, sizeof set, &set);
            int c = sched_getcpu();
            if (c != last_cpu) w->moves++;
            last_cpu = c;
        }
        // An extra syscall between rounds: every entry saves the FPU and the
        // return loads it again lazily.
        syscall(SYS_getpid);
    }
    return NULL;
}

// A thread that takes signals inside a tight syscall loop while its creator
// keeps sending it SIGUSR1. The handler only counts.
static atomic_int sigs;

static void sighand(int s) {
    (void)s;
    atomic_fetch_add(&sigs, 1);
}

struct sigworker {
    int bad;
    int count;
};

static void *sig_main(void *arg) {
    struct sigworker *w = arg;
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = sighand;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART;
    sigaction(SIGUSR1, &sa, NULL);
    unsigned char want[16] __attribute__((aligned(16)));
    for (int j = 0; j < 16; j++) want[j] = (unsigned char)(0x50 + j);
    for (int i = 0; i < 20000; i++) {
        unsigned char got[16];
        // getpid with the vector in xmm0, then read it back after the call.
        __asm__ volatile("movdqu %1, %%xmm0\n\t"
                         "movl $39, %%eax\n\t"
                         "syscall\n\t"
                         "movdqu %%xmm0, %0"
                         : "=m"(got)
                         : "m"(want)
                         : "rax", "rcx", "r11", "xmm0", "cc", "memory");
        if (memcmp(got, want, 16) != 0) w->bad++;
        w->count++;
    }
    return NULL;
}

struct inh {
    unsigned int mx;
    unsigned short cw;
};

static void *inherit_main(void *arg) {
    struct inh *q = arg;
    q->mx = get_mxcsr();
    q->cw = get_cw();
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = handler;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR1, &sa, NULL);

    // (1) A signal taken by this thread must not change its MXCSR.
    set_mxcsr(CV_TST);
    raise(SIGUSR1);
    unsigned int after = get_mxcsr();
    check((after & MXCSR_CTL) == (CV_TST & MXCSR_CTL), "MXCSR 0x9FC0 survives a signal and its handler");
    if ((after & MXCSR_CTL) != (CV_TST & MXCSR_CTL)) printf("  MXCSR after signal: %#x\n", after);
    set_mxcsr(CV_DEFAULT);

    // (2) A new thread inherits MXCSR and the x87 control word.
    set_mxcsr(CV_TST);
    set_cw(CW_TST);
    struct inh ih = {0, 0};
    pthread_t th;
    pthread_create(&th, NULL, inherit_main, &ih);
    pthread_join(th, NULL);
    check((ih.mx & MXCSR_CTL) == (CV_TST & MXCSR_CTL), "a new thread inherits MXCSR");
    check((ih.cw & CW_CTL) == (CW_TST & CW_CTL), "a new thread inherits the x87 control word");
    set_mxcsr(CV_DEFAULT);
    set_cw(CW_DEFAULT);

    // (3) Worker threads: vectors, MXCSR and x87 control word across futex
    // sleeps, signals, syscalls and core moves.
    atomic_int go = 0;
    struct worker ws[THREADS];
    pthread_t ids[THREADS];
    memset(ws, 0, sizeof ws);
    for (int i = 0; i < THREADS; i++) {
        ws[i].index = i;
        ws[i].cpu_first = i % 4;
        ws[i].first_xmm_bad = -1;
        ws[i].go = &go;
        pthread_create(&ids[i], NULL, worker_main, &ws[i]);
    }
    while (atomic_load(&go) < THREADS) sched_yield();
    // Sail signals at the workers while they run.
    int sent = 0;
    struct timespec pause = {0, 500 * 1000};
    for (int k = 0; k < 60; k++) {
        for (int i = 0; i < THREADS; i++) {
            pthread_kill(ids[i], SIGUSR1);
            sent++;
        }
        nanosleep(&pause, NULL);
    }
    for (int i = 0; i < THREADS; i++) pthread_join(ids[i], NULL);
    int bx = 0, bm = 0, bc = 0, moves = 0, sleeps = 0, first_bad = -1;
    for (int i = 0; i < THREADS; i++) {
        bx += ws[i].bad_xmm;
        bm += ws[i].bad_mxcsr;
        bc += ws[i].bad_cw;
        moves += ws[i].moves;
        sleeps += ws[i].sleeps;
        if (first_bad < 0 && ws[i].first_xmm_bad >= 0) first_bad = ws[i].first_xmm_bad;
    }
    printf("workers: %d sleeps, %d core moves, %d signals sent\n", sleeps, moves, sent);
    check(bx == 0, "all 16 XMM registers keep their values across futex sleeps and core moves");
    if (bx) printf("  %d bad vectors, first register %d\n", bx, first_bad);
    check(bm == 0, "MXCSR keeps its control bits across futex sleeps and core moves");
    if (bm) printf("  %d MXCSR mismatches\n", bm);
    check(bc == 0, "the x87 control word keeps its value across futex sleeps and core moves");
    if (bc) printf("  %d control-word mismatches\n", bc);
    check(moves > 0, "the workers really moved between cores");

    // (4) Signals during a tight syscall loop: the handler runs and returns
    // many times; the vector must survive every one.
    atomic_store(&sigs, 0);
    struct sigworker sw = {0, 0};
    pthread_t sids[2];
    for (int i = 0; i < 2; i++) pthread_create(&sids[i], NULL, sig_main, &sw);
    for (int k = 0; k < 60; k++) {
        pthread_kill(sids[0], SIGUSR1);
        pthread_kill(sids[1], SIGUSR1);
        nanosleep(&pause, NULL);
    }
    for (int i = 0; i < 2; i++) pthread_join(sids[i], NULL);
    printf("signal loop: %d signals taken, %d syscalls\n", atomic_load(&sigs), sw.count);
    check(sw.bad == 0 && atomic_load(&sigs) > 0, "XMM survives repeated signals inside syscalls");

    printf("fpu state: %s\n", failures ? "failed" : "all ok");
    return failures != 0;
}
