#include <vlc/vlc.h>
#include <errno.h>
#include <semaphore.h>
#include <signal.h>
#include <stddef.h>
#include <stdlib.h>

static sem_t done;

static void stop(void *data)
{
    (void)data;
    sem_post(&done);
}

int main(int argc, const char *argv[])
{
    signal(SIGPIPE, SIG_IGN);
    sem_init(&done, 0, 0);
    const char **args = calloc((size_t)argc + 1, sizeof *args);
    if (args == NULL)
        return 1;
    int n = 0;
    args[n++] = "--key-quit=Ctrl+q\tq";
    for (int i = 1; i < argc; i++)
        args[n++] = argv[i];
    libvlc_instance_t *vlc = libvlc_new(n, args);
    if (vlc == NULL)
        return 1;
    libvlc_set_exit_handler(vlc, stop, NULL);
    libvlc_set_app_id(vlc, "org.VideoLAN.VLC", "3.0.24", "VLC media player");
    libvlc_set_user_agent(vlc, "VLC media player", "VLC/3.0.24");
    libvlc_add_intf(vlc, "hotkeys,none");
    int ret = 1;
    if (libvlc_add_intf(vlc, NULL) == 0) {
        libvlc_playlist_play(vlc, -1, 0, NULL);
        while (sem_wait(&done) != 0 && errno == EINTR)
            ;
        ret = 0;
    }
    libvlc_release(vlc);
    free(args);
    return ret;
}
