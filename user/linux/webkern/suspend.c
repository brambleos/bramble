#include "common.h"

#include <setjmp.h>
#include <ucontext.h>
#include <sys/ucontext.h>
#ifndef REG_CS
#define REG_CS 18 // segment registers start after rip (16) and eflags (17)
#endif

#define MUTATORS 6
#define ROUNDS 300

#if defined(__aarch64__)
__asm__(".text\n"
        ".global wk_spin\n"
        ".type wk_spin, %function\n"
        "wk_spin:\n"
        "  stp x29, x30, [sp, #-96]!\n"
        "  mov x29, sp\n"
        "  stp x19, x20, [sp, #16]\n"
        "  stp x21, x22, [sp, #32]\n"
        "  stp d8, d9, [sp, #48]\n"
        "  str x23, [sp, #64]\n"
        "  mov x19, x0\n"
        "  add x20, x0, #1\n"
        "  mov x21, x1\n"
        "  mov x22, x2\n"
        "  fmov d8, x19\n"
        "  fmov d9, x20\n"
        "  mov x23, #0\n"
        "1:\n"
        "  add x23, x23, #1\n"
        "  str x23, [x22]\n"
        "  ldr x9, [x21]\n"
        "  cbz x9, 1b\n"
        "  mov x0, x23\n"
        "  ldr x23, [sp, #64]\n"
        "  ldp d8, d9, [sp, #48]\n"
        "  ldp x21, x22, [sp, #32]\n"
        "  ldp x19, x20, [sp, #16]\n"
        "  ldp x29, x30, [sp], #96\n"
        "  ret\n"
        ".global wk_spin_end\n"
        "wk_spin_end:\n"
        "  nop\n"
        ".global wk_load\n"
        ".type wk_load, %function\n"
        "wk_load:\n"
        "  ldr x0, [x0]\n"
        "  ret\n");
#else
// The x86_64 form of the same test: the callee-saved GPRs carry the
// magic and pointers, xmm8/xmm9 carry the magic as doubles so the
// kernel's xsave save/restore is exercised, and the loop spins on the
// stop flag. wk_load is two bytes so the skip handler steps two.
__asm__(".text\n"
        ".global wk_spin\n"
        ".type wk_spin, %function\n"
        "wk_spin:\n"
        "  pushq %rbx\n"
        "  pushq %rbp\n"
        "  pushq %r12\n"
        "  pushq %r13\n"
        "  pushq %r14\n"
        "  pushq %r15\n"
        "  movq %rdi, %r12\n"
        "  leaq 1(%rdi), %r13\n"
        "  movq %rsi, %r14\n"
        "  movq %rdx, %r15\n"
        "  movq %r12, %xmm8\n"
        "  leaq 1(%r12), %r11\n"
        "  movq %r11, %xmm9\n"
        "  xorl %ebx, %ebx\n"
        "1:\n"
        "  addq $1, %rbx\n"
        "  movq %rbx, (%r15)\n"
        "  movq (%r14), %rax\n"
        "  testq %rax, %rax\n"
        "  jz 1b\n"
        "  movq %rbx, %rax\n"
        "  popq %r15\n"
        "  popq %r14\n"
        "  popq %r13\n"
        "  popq %r12\n"
        "  popq %rbp\n"
        "  popq %rbx\n"
        "  ret\n"
        ".global wk_spin_end\n"
        "wk_spin_end:\n"
        "  nop\n"
        ".global wk_load\n"
        ".type wk_load, %function\n"
        "wk_load:\n"
        "  movl (%rdi), %eax\n"
        "  ret\n");
#endif

long wk_spin(long magic, volatile long *stop, volatile long *count);
long wk_load(void *at);
extern char wk_spin_end[];

struct mutator {
    pthread_t th;
    pid_t tid;
    long magic;
    volatile long stop;
    volatile long count;
    char *stack_lo, *stack_hi;
    int suspend_count;
    ucontext_t *volatile ctx;
    int handler_tid;
};

static _Atomic(struct mutator *) target;
static sem_t handshake;
static atomic_int ready;

static void on_suspend_resume(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)si;
    struct mutator *m = atomic_load(&target);
    if (m->suspend_count) return;
    m->handler_tid = tid();
    m->ctx = uc;
    sem_post(&handshake);
    sigset_t s;
    sigfillset(&s);
    sigdelset(&s, SIGUSR1);
    sigsuspend(&s);
    m->ctx = NULL;
    sem_post(&handshake);
}

static void *mutate(void *arg) {
    struct mutator *m = arg;
    m->tid = tid();
    pthread_attr_t a;
    void *addr;
    size_t size;
    pthread_getattr_np(pthread_self(), &a);
    pthread_attr_getstack(&a, &addr, &size);
    m->stack_lo = addr;
    m->stack_hi = (char *)addr + size;
    atomic_fetch_add(&ready, 1);
    wk_spin(m->magic, &m->stop, &m->count);
    return NULL;
}

static int suspend(struct mutator *m) {
    atomic_store(&target, m);
    if (pthread_kill(m->th, SIGUSR1) != 0) return 0;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += 5;
    while (sem_timedwait(&handshake, &until) != 0)
        if (errno != EINTR) return 0;
    m->suspend_count++;
    return m->ctx != NULL;
}

static int resume(struct mutator *m) {
    atomic_store(&target, m);
    if (pthread_kill(m->th, SIGUSR1) != 0) return 0;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += 5;
    while (sem_timedwait(&handshake, &until) != 0)
        if (errno != EINTR) return 0;
    m->suspend_count--;
    return 1;
}

#if defined(__aarch64__)
struct fpsimd {
    uint32_t magic, size, fpsr, fpcr;
    __uint128_t v[32];
};
#endif

#if defined(__aarch64__)
static const char *inspect(struct mutator *m) {
    mcontext_t *mc = &m->ctx->uc_mcontext;
    if (m->handler_tid != m->tid) return "the handler ran on the wrong thread";
    if (mc->regs[19] != (unsigned long)m->magic || mc->regs[20] != (unsigned long)m->magic + 1) return "x19/x20 are wrong";
    if (mc->regs[21] != (unsigned long)&m->stop || mc->regs[22] != (unsigned long)&m->count) return "x21/x22 are wrong";
    if (mc->pc < (unsigned long)wk_spin || mc->pc >= (unsigned long)wk_spin_end) return "pc is outside the spinning loop";
    if (mc->sp < (unsigned long)m->stack_lo || mc->sp >= (unsigned long)m->stack_hi) return "sp is outside the thread's stack";
    if ((mc->pstate & 0xf) != 0) return "pstate is not EL0t";
    if (mc->regs[29] < mc->sp || mc->regs[29] >= (unsigned long)m->stack_hi) return "fp is outside the stack";
    struct fpsimd *f = (struct fpsimd *)mc->__reserved;
    if (f->magic != FPSIMD_MAGIC || f->size != 528) return "no FPSIMD record at the start of __reserved";
    if ((uint64_t)f->v[8] != (uint64_t)m->magic || (uint64_t)f->v[9] != (uint64_t)m->magic + 1) return "v8/v9 are wrong";
    return NULL;
}
#else
static const char *inspect(struct mutator *m) {
    mcontext_t *mc = &m->ctx->uc_mcontext;
    if (m->handler_tid != m->tid) return "the handler ran on the wrong thread";
    if (mc->gregs[REG_R12] != (unsigned long)m->magic || mc->gregs[REG_R13] != (unsigned long)m->magic + 1) return "r12/r13 are wrong";
    if (mc->gregs[REG_R14] != (unsigned long)&m->stop || mc->gregs[REG_R15] != (unsigned long)&m->count) return "r14/r15 are wrong";
    if (mc->gregs[REG_RIP] < (unsigned long)wk_spin || mc->gregs[REG_RIP] >= (unsigned long)wk_spin_end) return "rip is outside the spinning loop";
    if (mc->gregs[REG_RSP] < (unsigned long)m->stack_lo || mc->gregs[REG_RSP] >= (unsigned long)m->stack_hi) return "rsp is outside the thread's stack";
    if ((mc->gregs[REG_CS] & 3) != 3) return "cs is not user mode";
    if (mc->gregs[REG_RBP] < mc->gregs[REG_RSP] || mc->gregs[REG_RBP] >= (unsigned long)m->stack_hi) return "rbp is outside the stack";
    return NULL;
}
#endif

static void gc_suspension(void) {
    struct sigaction sa = {0};
    sa.sa_sigaction = on_suspend_resume;
    sigfillset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART | SA_SIGINFO;
    check(sigaction(SIGUSR1, &sa, NULL) == 0, "SA_SIGINFO|SA_RESTART handler for SIGUSR1 with every signal masked");
    sem_init(&handshake, 0, 0);
    static struct mutator ms[MUTATORS];
    atomic_store(&ready, 0);
    for (int i = 0; i < MUTATORS; i++) {
        ms[i] = (struct mutator){ .magic = 0x5a5a0000l + i * 0x100 };
        pthread_create(&ms[i].th, NULL, mutate, &ms[i]);
    }
    while (atomic_load(&ready) < MUTATORS) sched_yield();
    sleep_ms(20);
    const char *why = NULL;
    int stalled = 0, failed_suspend = 0;
    long t0 = now_ms();
    long counts[MUTATORS];
    for (int r = 0; r < ROUNDS && !why && !failed_suspend; r++) {
        for (int i = 0; i < MUTATORS; i++)
            if (!suspend(&ms[i])) {
                failed_suspend = i + 1;
                break;
            }
        if (failed_suspend) break;
        for (int i = 0; i < MUTATORS; i++) counts[i] = ms[i].count;
        for (int i = 0; i < MUTATORS && !why; i++) {
            why = inspect(&ms[i]);
            if (ms[i].count != counts[i]) why = "a suspended thread kept running";
        }
        for (int i = 0; i < MUTATORS; i++) resume(&ms[i]);
        if (r % 50 == 49) {
            sleep_ms(2);
            for (int i = 0; i < MUTATORS; i++)
                if (ms[i].count == counts[i]) stalled++;
        }
    }
    long el = now_ms() - t0;
    check(!failed_suspend, "pthread_kill suspends each of %d spinning threads (failed on thread %d)", MUTATORS, failed_suspend);
#if defined(__aarch64__)
    check(!why, "the handler's ucontext has the thread's x19-x22, sp, fp, pc, pstate and v8/v9 (%s)", why ? why : "all right");
#else
    check(!why, "the handler's ucontext has the thread's r12-r15, rsp, rbp, rip and cs (%s)", why ? why : "all right");
#endif
    check(!stalled, "%d rounds of suspend-all, read registers, resume-all in %ld ms; threads run between rounds (%d stalls)", ROUNDS, el, stalled);
    for (int i = 0; i < MUTATORS; i++) ms[i].stop = 1;
    for (int i = 0; i < MUTATORS; i++) pthread_join(ms[i].th, NULL);
}

static int blocked_pipe[2];
static volatile long blocked_result;

static void *blocked_reader(void *arg) {
    struct mutator *m = arg;
    m->tid = tid();
    char c;
    atomic_fetch_add(&ready, 1);
    blocked_result = read(blocked_pipe[0], &c, 1);
    return NULL;
}

static void blocked_suspension(void) {
    pipe(blocked_pipe);
    static struct mutator m;
    m = (struct mutator){ 0 };
    atomic_store(&ready, 0);
    blocked_result = -2;
    pthread_create(&m.th, NULL, blocked_reader, &m);
    while (atomic_load(&ready) < 1) sched_yield();
    sleep_ms(30);
    int ok = suspend(&m);
    check(ok && m.handler_tid == m.tid, "a thread blocked in read() is suspended");
    if (ok) {
        mcontext_t *mc = &m.ctx->uc_mcontext;
#if defined(__aarch64__)
        check(mc->sp != 0 && mc->pc != 0, "its context has sp and pc");
#else
        check(mc->gregs[REG_RSP] != 0 && mc->gregs[REG_RIP] != 0, "its context has rsp and rip");
#endif
    }
    resume(&m);
    sleep_ms(20);
    check(blocked_result == -2, "after resuming, read() restarts under SA_RESTART instead of failing");
    write(blocked_pipe[1], "r", 1);
    pthread_join(m.th, NULL);
    check(blocked_result == 1, "and returns the byte written later (%ld)", blocked_result);
    close(blocked_pipe[0]);
    close(blocked_pipe[1]);
}

static char *guard;
static volatile int segv_seen, segv_code;
static void *volatile segv_addr;
static volatile unsigned long segv_fault_address;

static void on_segv_fix(int sig, siginfo_t *si, void *ucv) {
    (void)sig;
    ucontext_t *uc = ucv;
    segv_seen++;
    segv_code = si->si_code;
    segv_addr = si->si_addr;
#if defined(__aarch64__)
    segv_fault_address = uc->uc_mcontext.fault_address;
#else
    segv_fault_address = (unsigned long)si->si_addr; // no ucontext fault_address on x86
#endif
    mprotect(guard, 4096, PROT_READ | PROT_WRITE);
}

static void on_segv_skip(int sig, siginfo_t *si, void *ucv) {
    (void)sig;
    ucontext_t *uc = ucv;
    segv_seen++;
    segv_code = si->si_code;
    segv_addr = si->si_addr;
#if defined(__aarch64__)
    uc->uc_mcontext.regs[0] = 1234;
    uc->uc_mcontext.pc += 4;
#else
    uc->uc_mcontext.gregs[REG_RAX] = 1234;
    uc->uc_mcontext.gregs[REG_RIP] += 2; // the faulting load is two bytes on x86
#endif
}

static void *segv_thread(void *arg) {
    (void)arg;
    guard = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    struct sigaction sa = {0};
    sa.sa_sigaction = on_segv_fix;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, NULL);
    segv_seen = 0;
    guard[100] = 'w';
    check(segv_seen == 1 && guard[100] == 'w', "a SIGSEGV handler on a second thread mprotects the page and the store is retried");
    check(segv_code == SEGV_ACCERR && segv_addr == guard + 100, "si_code SEGV_ACCERR and si_addr is the faulting address (%d, %p)", segv_code, segv_addr);
    check(segv_fault_address == (unsigned long)(guard + 100), "uc_mcontext.fault_address is the faulting address");
    mprotect(guard, 4096, PROT_NONE);
    sa.sa_sigaction = on_segv_skip;
    sigaction(SIGSEGV, &sa, NULL);
    segv_seen = 0;
    long v = wk_load(guard + 8);
#if defined(__aarch64__)
    check(segv_seen == 1 && v == 1234, "a handler that sets x0 and steps pc past the load resumes there (%ld)", v);
#else
    check(segv_seen == 1 && v == 1234, "a handler that sets eax and steps rip past the load resumes there (%ld)", v);
#endif
    munmap(guard, 4096);
    char *hole = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(hole, 4096);
    segv_seen = 0;
    v = wk_load(hole);
    check(segv_seen == 1 && v == 1234 && segv_code == SEGV_MAPERR, "an unmapped address gives SEGV_MAPERR (%d)", segv_code);
    signal(SIGSEGV, SIG_DFL);
    return NULL;
}

static volatile int bus_seen, bus_code;
static int bus_fd;

static void on_bus(int sig, siginfo_t *si, void *ucv) {
    (void)sig;
    (void)ucv;
    bus_seen++;
    bus_code = si->si_code;
    ftruncate(bus_fd, 8192);
}

static void faults(void) {
    pthread_t t;
    pthread_create(&t, NULL, segv_thread, NULL);
    pthread_join(t, NULL);

    bus_fd = memfd_create("bus", MFD_CLOEXEC);
    ftruncate(bus_fd, 4096);
    char *m = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, bus_fd, 0);
    struct sigaction sa = {0};
    sa.sa_sigaction = on_bus;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGBUS, &sa, NULL);
    bus_seen = 0;
    m[4096 + 10] = 'b';
    check(bus_seen == 1 && bus_code == BUS_ADRERR, "touching a shared map past the end of its memfd raises SIGBUS BUS_ADRERR (%d, code %d)", bus_seen, bus_code);
    check(m[4096 + 10] == 'b', "a handler that grows the memfd lets the store finish");
    signal(SIGBUS, SIG_DFL);
    munmap(m, 8192);
    close(bus_fd);
}

static char *alt_lo, *alt_hi;
static volatile int on_alt, alt_flags_inside;
static sigjmp_buf overflow_jump;

static void on_alt_signal(int sig) {
    (void)sig;
    char here;
    on_alt = &here >= alt_lo && &here < alt_hi;
    stack_t now;
    sigaltstack(NULL, &now);
    alt_flags_inside = now.ss_flags;
}

static void on_overflow(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)si;
    (void)uc;
    char here;
    on_alt = &here >= alt_lo && &here < alt_hi;
    siglongjmp(overflow_jump, 1);
}

static volatile int never;

__attribute__((noinline)) static int deeper(int n) {
    volatile char pad[1024];
    pad[0] = (char)n;
    if (never) return 0;
    return deeper(n + 1) + pad[0];
}

static void *alt_thread(void *arg) {
    (void)arg;
    size_t size = 64 * 1024;
    alt_lo = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    alt_hi = alt_lo + size;
    stack_t ss = { .ss_sp = alt_lo, .ss_size = size, .ss_flags = 0 }, old;
    check(sigaltstack(&ss, &old) == 0 && (old.ss_flags & SS_DISABLE), "sigaltstack installs a 64 KiB alternate stack");
    stack_t back;
    check(sigaltstack(NULL, &back) == 0 && back.ss_sp == alt_lo && back.ss_size == size && back.ss_flags == 0, "sigaltstack reads it back");
    struct sigaction sa = {0};
    sa.sa_handler = on_alt_signal;
    sa.sa_flags = SA_ONSTACK;
    sigaction(SIGUSR2, &sa, NULL);
    on_alt = 0;
    pthread_kill(pthread_self(), SIGUSR2);
    check(on_alt, "an SA_ONSTACK handler runs on the alternate stack");
    check(alt_flags_inside == SS_ONSTACK, "sigaltstack inside the handler reports SS_ONSTACK (%d)", alt_flags_inside);
    sa.sa_handler = SIG_DFL;
    sigaction(SIGUSR2, &sa, NULL);
    sa.sa_sigaction = on_overflow;
    sa.sa_flags = SA_ONSTACK | SA_SIGINFO;
    sigaction(SIGSEGV, &sa, NULL);
    on_alt = 0;
    if (sigsetjmp(overflow_jump, 1) == 0) deeper(0);
    check(on_alt, "a stack overflow's SIGSEGV is handled on the alternate stack and recovered with siglongjmp");
    signal(SIGSEGV, SIG_DFL);
    ss.ss_flags = SS_DISABLE;
    sigaltstack(&ss, NULL);
    return NULL;
}

static void alternate_stacks(void) {
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setstacksize(&a, 256 * 1024);
    pthread_t t;
    pthread_create(&t, &a, alt_thread, NULL);
    pthread_join(t, NULL);
}

static volatile pid_t usr2_tid;

static void on_usr2(int sig) {
    (void)sig;
    usr2_tid = tid();
}

static atomic_int helper_go;

static void *helper(void *arg) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR2);
    pthread_sigmask(SIG_UNBLOCK, &s, NULL);
    *(pid_t *)arg = tid();
    while (!atomic_load(&helper_go)) sleep_ms(1);
    return NULL;
}

static void process_signal_routing(void) {
    signal(SIGUSR2, on_usr2);
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR2);
    pthread_sigmask(SIG_BLOCK, &s, NULL);
    pid_t helper_tid = 0;
    pthread_t t;
    atomic_store(&helper_go, 0);
    pthread_create(&t, NULL, helper, &helper_tid);
    sleep_ms(20);
    usr2_tid = 0;
    kill(getpid(), SIGUSR2);
    sleep_ms(50);
    check(usr2_tid == helper_tid, "a process signal goes to the thread that does not block it (%d, want %d)", usr2_tid, helper_tid);
    atomic_store(&helper_go, 1);
    pthread_join(t, NULL);
    pthread_sigmask(SIG_UNBLOCK, &s, NULL);
    signal(SIGUSR2, SIG_DFL);
}

void test_suspend(void) {
    note("%d cores", cores());
    gc_suspension();
    blocked_suspension();
    faults();
    alternate_stacks();
    process_signal_routing();
}
