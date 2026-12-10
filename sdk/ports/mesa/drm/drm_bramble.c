#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <xf86drm.h>

int drmIoctl(int fd, unsigned long request, void *arg)
{
    int ret;
    do {
        ret = ioctl(fd, request, arg);
    } while (ret == -1 && (errno == EINTR || errno == EAGAIN));
    return ret;
}

int drmCommandWrite(int fd, unsigned long index, void *data, unsigned long size)
{
    return drmIoctl(fd, DRM_IOC(DRM_IOC_WRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + index, size), data) ? -errno : 0;
}

int drmCommandWriteRead(int fd, unsigned long index, void *data, unsigned long size)
{
    return drmIoctl(fd, DRM_IOC(DRM_IOC_READWRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + index, size), data) ? -errno : 0;
}

int drmGetCap(int fd, uint64_t capability, uint64_t *value)
{
    struct drm_get_cap cap = {.capability = capability};
    int ret = drmIoctl(fd, DRM_IOCTL_GET_CAP, &cap);
    if (ret)
        return ret;
    *value = cap.value;
    return 0;
}

static char *copy(const char *s, int *len)
{
    *len = strlen(s);
    return strdup(s);
}

drmVersionPtr drmGetVersion(int fd)
{
    char name[32] = "vc4", date[32] = "20261209", desc[64] = "Bramble VideoCore IV V3D";
    struct drm_version k;
    drmVersionPtr v = calloc(1, sizeof(*v));
    if (!v)
        return NULL;
    memset(&k, 0, sizeof k);
    k.name = name;
    k.name_len = sizeof name - 1;
    k.date = date;
    k.date_len = sizeof date - 1;
    k.desc = desc;
    k.desc_len = sizeof desc - 1;
    if (drmIoctl(fd, DRM_IOCTL_VERSION, &k) == 0) {
        name[k.name_len < sizeof name ? k.name_len : sizeof name - 1] = 0;
        date[k.date_len < sizeof date ? k.date_len : sizeof date - 1] = 0;
        desc[k.desc_len < sizeof desc ? k.desc_len : sizeof desc - 1] = 0;
        v->version_major = k.version_major;
        v->version_minor = k.version_minor;
        v->version_patchlevel = k.version_patchlevel;
    } else {
        v->version_minor = 4;
    }
    v->name = copy(name, &v->name_len);
    v->date = copy(date, &v->date_len);
    v->desc = copy(desc, &v->desc_len);
    if (!v->name || !v->date || !v->desc) {
        drmFreeVersion(v);
        return NULL;
    }
    return v;
}

void drmFreeVersion(drmVersionPtr v)
{
    if (!v)
        return;
    free(v->name);
    free(v->date);
    free(v->desc);
    free(v);
}

static int unsupported(void)
{
    errno = ENOSYS;
    return -ENOSYS;
}

int drmPrimeHandleToFD(int fd, uint32_t handle, uint32_t flags, int *prime_fd)
{
    (void)fd, (void)handle, (void)flags, (void)prime_fd;
    return unsupported();
}

int drmPrimeFDToHandle(int fd, int prime_fd, uint32_t *handle)
{
    (void)fd, (void)prime_fd, (void)handle;
    return unsupported();
}

static int call(int fd, unsigned long request, void *arg)
{
    return drmIoctl(fd, request, arg) ? -errno : 0;
}

int drmSyncobjCreate(int fd, uint32_t flags, uint32_t *handle)
{
    struct drm_syncobj_create args = {.flags = flags};
    int ret = call(fd, DRM_IOCTL_SYNCOBJ_CREATE, &args);
    if (ret == 0)
        *handle = args.handle;
    return ret;
}

int drmSyncobjDestroy(int fd, uint32_t handle)
{
    struct drm_syncobj_destroy args = {.handle = handle};
    return call(fd, DRM_IOCTL_SYNCOBJ_DESTROY, &args);
}

int drmSyncobjHandleToFD(int fd, uint32_t handle, int *obj_fd)
{
    (void)fd, (void)handle, (void)obj_fd;
    return unsupported();
}

int drmSyncobjFDToHandle(int fd, int obj_fd, uint32_t *handle)
{
    (void)fd, (void)obj_fd, (void)handle;
    return unsupported();
}

int drmSyncobjImportSyncFile(int fd, uint32_t handle, int sync_file_fd)
{
    struct bramble_sync_file file;
    struct bramble_syncobj_fence args = {.handle = handle, .set = 1};
    if (pread(sync_file_fd, &file, sizeof file, 0) != (ssize_t)sizeof file || file.magic != BRAMBLE_SYNC_FILE_MAGIC) {
        errno = EINVAL;
        return -EINVAL;
    }
    args.fence = file.fence;
    return call(fd, DRM_IOCTL_BRAMBLE_SYNCOBJ_FENCE, &args);
}

int drmSyncobjExportSyncFile(int fd, uint32_t handle, int *sync_file_fd)
{
    struct bramble_syncobj_fence args = {.handle = handle};
    struct bramble_sync_file file = {.magic = BRAMBLE_SYNC_FILE_MAGIC};
    int ret = call(fd, DRM_IOCTL_BRAMBLE_SYNCOBJ_FENCE, &args), out;
    if (ret)
        return ret;
    file.fence = args.fence;
    out = memfd_create("bramble-sync-file", MFD_CLOEXEC);
    if (out < 0)
        return -errno;
    if (pwrite(out, &file, sizeof file, 0) != (ssize_t)sizeof file) {
        ret = errno ? -errno : -EIO;
        close(out);
        return ret;
    }
    *sync_file_fd = out;
    return 0;
}

int drmSyncobjWait(int fd, uint32_t *handles, unsigned num_handles, int64_t timeout_nsec, unsigned flags, uint32_t *first_signaled)
{
    struct drm_syncobj_wait args = {
        .handles = (uintptr_t)handles,
        .timeout_nsec = timeout_nsec,
        .count_handles = num_handles,
        .flags = flags,
    };
    int ret = call(fd, DRM_IOCTL_SYNCOBJ_WAIT, &args);
    if (ret == 0 && first_signaled)
        *first_signaled = args.first_signaled;
    return ret;
}

int drmSyncobjReset(int fd, const uint32_t *handles, uint32_t handle_count)
{
    struct drm_syncobj_array args = {.handles = (uintptr_t)handles, .count_handles = handle_count};
    return call(fd, DRM_IOCTL_SYNCOBJ_RESET, &args);
}

int drmSyncobjSignal(int fd, const uint32_t *handles, uint32_t handle_count)
{
    struct drm_syncobj_array args = {.handles = (uintptr_t)handles, .count_handles = handle_count};
    return call(fd, DRM_IOCTL_SYNCOBJ_SIGNAL, &args);
}

int drmSyncobjTimelineSignal(int fd, const uint32_t *handles, uint64_t *points, uint32_t handle_count)
{
    (void)fd, (void)handles, (void)points, (void)handle_count;
    return unsupported();
}

int drmSyncobjTimelineWait(int fd, uint32_t *handles, uint64_t *points, unsigned num_handles, int64_t timeout_nsec, unsigned flags, uint32_t *first_signaled)
{
    (void)fd, (void)handles, (void)points, (void)num_handles, (void)timeout_nsec, (void)flags, (void)first_signaled;
    return unsupported();
}

int drmSyncobjQuery2(int fd, uint32_t *handles, uint64_t *points, uint32_t handle_count, uint32_t flags)
{
    (void)fd, (void)handles, (void)points, (void)handle_count, (void)flags;
    return unsupported();
}

int drmSyncobjTransfer(int fd, uint32_t dst_handle, uint64_t dst_point, uint32_t src_handle, uint64_t src_point, uint32_t flags)
{
    struct drm_syncobj_transfer args = {
        .src_handle = src_handle,
        .dst_handle = dst_handle,
        .src_point = src_point,
        .dst_point = dst_point,
        .flags = flags,
    };
    return call(fd, DRM_IOCTL_SYNCOBJ_TRANSFER, &args);
}
