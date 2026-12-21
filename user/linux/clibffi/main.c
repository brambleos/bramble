/*
 * clibffi — libffi closures.
 *
 * A closure is a small executable trampoline that hands its arguments to a
 * C function and hands back the result. libffi's dynamic trampoline writes
 * that code into a page it can both write and execute, and this kernel
 * hands such a page to no app without the JIT note. This test links libffi
 * with its static trampoline instead: a fixed code table, compiled into the
 * program, that reads each closure's parameters from the page mapped right
 * after it. Getting that table into a read-only, executable mapping is the
 * part that used to fail: libffi finds the mapping that holds the table
 * through /proc/self/maps, opens the path of that line, checks the line's
 * inode against fstat of the file, and re-maps the table read-only. If the
 * maps lookup cannot work, a sealed memfd carries the table. Either way
 * nothing on the path is writable-executable, and this app has no JIT note.
 *
 * So: allocate closures, call them — here and from another thread — and the
 * closure path works for an ordinary program.
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <ffi.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("clibffi: %s\n", what);
    } else {
        failures++;
        printf("clibffi: FAIL: %s\n", what);
    }
}

typedef struct {
    unsigned a;
    unsigned b;
} pair;

static unsigned count_calls;
static unsigned long long count_sum;
static ffi_type *args3[3] = { &ffi_type_uint32, &ffi_type_uint32, &ffi_type_uint64 };
static unsigned long long (*tramp)(unsigned, unsigned, unsigned long long);

static void three(ffi_cif *cif, void *ret, void **args, void *user) {
    (void) cif;
    unsigned a, b;
    unsigned long long c;
    memcpy(&a, args[0], sizeof a);
    memcpy(&b, args[1], sizeof b);
    memcpy(&c, args[2], sizeof c);
    unsigned long long r = (unsigned long long) a * 3 + (unsigned long long) b * 7 + c % 97 + (unsigned long long) (uintptr_t) user;
    memcpy(ret, &r, sizeof r);
}

/* A struct does not come back in a register, because libffi sees only the
   type's size and alignment, not its members, and a two-word struct of its
   own choosing may be returned through memory. The way a callback hands a
   struct out is through a pointer the caller gives it, which is how a C
   caller would use one anyway. */
static void fill(ffi_cif *cif, void *ret, void **args, void *user) {
    (void) cif;
    (void) ret;
    (void) user;
    unsigned a, b;
    unsigned long long c;
    memcpy(&a, args[0], sizeof a);
    memcpy(&b, args[1], sizeof b);
    memcpy(&c, args[2], sizeof c);
    (void) c;
    pair *out = (pair *) c;
    out->a = a + 100;
    out->b = b + 200;
}

static void count(ffi_cif *cif, void *ret, void **args, void *user) {
    (void) cif;
    (void) ret;
    (void) user;
    unsigned a, b;
    unsigned long long c;
    memcpy(&a, args[0], sizeof a);
    memcpy(&b, args[1], sizeof b);
    memcpy(&c, args[2], sizeof c);
    count_calls++;
    count_sum += (unsigned long long) a + (unsigned long long) b + c;
}

static void *thread(void *arg) {
    (void) arg;
    for (unsigned i = 0; i < 256; i++) {
        unsigned long long want = (unsigned long long) i * 3 + (unsigned long long) (i + 1) * 7 + (i * 13) % 97 + 5;
        if (tramp(i, i + 1, i * 13) != want) {
            failures++;
            printf("clibffi: FAIL: thread call %u answered wrong\n", i);
            return NULL;
        }
    }
    printf("clibffi: thread calls answered correctly\n");
    return NULL;
}

static ffi_closure *make(ffi_cif *cif, void (*fn)(ffi_cif *, void *, void **, void *), void *user, void **code) {
    ffi_closure *cl = ffi_closure_alloc(sizeof *cl, code);
    if (cl == 0 || ffi_prep_closure_loc(cl, cif, fn, user, *code) != FFI_OK) {
        if (cl != 0) {
            ffi_closure_free(cl);
        }
        return 0;
    }
    return cl;
}

/* The kernel fix under the trampoline: /proc/self/maps must give, for each
   mapping, the inode stat(2) reports for that path. libffi refuses a line
   whose inode does not match, so prove the match on a variable of our own. */
static unsigned long long marker;

static void maps_check(void) {
    FILE *fp;
    char *line = 0;
    size_t n = 0;
    unsigned long start, end, offset, inode;
    char perm[8], dev[8];
    int off = 0, ok = -1;
    struct stat st;
    uintptr_t here = (uintptr_t) &marker;

    fp = fopen("/proc/self/maps", "r");
    if (fp == 0) {
        printf("clibffi: FAIL: /proc/self/maps did not open\n");
        failures++;
        return;
    }
    while (getline(&line, &n, fp) != -1) {
        int parsed = sscanf(line, "%lx-%lx %7s %lx %7s %lu%n", &start, &end, perm, &offset, dev, &inode, &off);
        if (parsed == 6 && here >= start && here < end) {
            if (line[off] == '\0') {
                break;
            }
            {
                char path[1024];
                const char *rest = line + off;
                while (*rest == ' ') {
                    rest++;
                }
                int i = 0;
                while (rest[i] != '\0' && rest[i] != '\n' && i < (int) sizeof path - 1) {
                    path[i] = rest[i];
                    i++;
                }
                path[i] = '\0';
                {
                    int fd = open(path, O_RDONLY);
                    if (fd < 0) {
                        printf("clibffi: FAIL: maps path %s did not open\n", path);
                        failures++;
                    } else {
                        if (fstat(fd, &st) == 0 && (unsigned long) st.st_ino == inode) {
                            ok = 1;
                            printf("clibffi: maps line inode %lu matches fstat of %s\n", inode, path);
                        } else {
                            printf("clibffi: FAIL: maps inode %lu != fstat inode %llu of %s\n", inode, (unsigned long long) st.st_ino, path);
                            failures++;
                        }
                        close(fd);
                    }
                }
                break;
            }
        }
    }
    if (ok == -1) {
        printf("clibffi: FAIL: no maps line contained our own variable\n");
        failures++;
    }
    free(line);
    fclose(fp);
}

int main(void) {
    void *code = 0;
    ffi_closure *cl;
    ffi_cif cif;

    maps_check();
    if (ffi_prep_cif(&cif, FFI_DEFAULT_ABI, 3, &ffi_type_uint64, args3) != FFI_OK) {
        printf("clibffi: FAIL: ffi_prep_cif\n");
        return 1;
    }
    printf("clibffi: cif prepared\n");

    /* The first closure is the moment the code table gets mapped; that is the
       step that used to die with no writable-executable page to map it from. */
    cl = make(&cif, three, (void *) (uintptr_t) 5, &code);
    check(cl != 0, "closure allocated");
    if (cl == 0) {
        return 1;
    }
    tramp = (unsigned long long (*) (unsigned, unsigned, unsigned long long)) code;
    printf("clibffi: closure initialised\n");

    {
        int bad = 0;
        for (unsigned i = 0; i < 256; i++) {
            unsigned long long want = (unsigned long long) i * 3 + (unsigned long long) (i + 1) * 7 + (i * 13) % 97 + 5;
            if (tramp(i, i + 1, i * 13) != want) {
                bad++;
            }
        }
        check(bad == 0, "256 trampoline calls answered correctly");
    }

    {
        pthread_t th;
        if (pthread_create(&th, 0, thread, 0) == 0) {
            pthread_join(th, 0);
        } else {
            printf("clibffi: FAIL: thread did not start\n");
            failures++;
        }
    }

    /* A second closure of the same table, writing a struct through a
       pointer the caller holds. A struct cannot be the return value here:
       libffi sees only the type's size and alignment, not its members, so
       the ABI it chooses for a returned struct need not be the one a C
       caller expects. Through a pointer it is plain memory. */
    {
        ffi_cif pcif;
        if (ffi_prep_cif(&pcif, FFI_DEFAULT_ABI, 3, &ffi_type_void, args3) == FFI_OK) {
            void *pc = 0;
            ffi_closure *pcl = make(&pcif, fill, 0, &pc);
            if (pcl) {
                void (*fill_fn)(unsigned, unsigned, pair *) = (void (*) (unsigned, unsigned, pair *)) pc;
                pair out = { 0, 0 };
                fill_fn(2, 3, &out);
                check(out.a == 102 && out.b == 203, "pointer-out closure filled its struct");
                ffi_closure_free(pcl);
            } else {
                printf("clibffi: FAIL: second closure did not allocate\n");
                failures++;
            }
        } else {
            printf("clibffi: FAIL: pointer cif did not prepare\n");
            failures++;
        }
    }

    /* A void closure. */
    {
        ffi_cif vcif;
        if (ffi_prep_cif(&vcif, FFI_DEFAULT_ABI, 3, &ffi_type_void, args3) == FFI_OK) {
            void *vc = 0;
            ffi_closure *pcl = make(&vcif, count, 0, &vc);
            if (pcl) {
                void (*void_fn)(unsigned, unsigned, unsigned long long) = (void (*) (unsigned, unsigned, unsigned long long)) vc;
                count_calls = 0;
                count_sum = 0;
                void_fn(1, 2, 3);
                check(count_calls == 1 && count_sum == 6, "void closure ran its function");
                ffi_closure_free(pcl);
            } else {
                printf("clibffi: FAIL: void closure did not allocate\n");
                failures++;
            }
        } else {
            printf("clibffi: FAIL: void cif did not prepare\n");
            failures++;
        }
    }

    ffi_closure_free(cl);
    if (failures) {
        printf("clibffi: %d failures\n", failures);
        return 1;
    }
    printf("clibffi: all closures worked without a writable-executable page\n");
    return 0;
}
