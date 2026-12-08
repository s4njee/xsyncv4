/* rusage-wrap OUT PROGRAM ARGS...: run PROGRAM, then write its peak RSS and CPU time to OUT.
 *
 * zero-exec uses it on the small-host stand-in, which has no GNU time. It stays a few
 * hundred KiB so that it costs nothing against the profile's memory cap. ru_maxrss of
 * RUSAGE_CHILDREN is the largest of the process tree's members that were waited for, so
 * a forking server such as rsync's is covered. OUT gets one line:
 *   maxrss_kib=N user_s=N.NNN sys_s=N.NNN status=N
 */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: rusage-wrap OUT PROGRAM [ARGS...]\n");
        return 2;
    }
    pid_t child = fork();
    if (child < 0) {
        perror("rusage-wrap: fork");
        return 126;
    }
    if (child == 0) {
        execvp(argv[2], argv + 2);
        perror("rusage-wrap: exec");
        _exit(127);
    }
    /* The server's stdin and stdout are the transfer; this process only waits. */
    signal(SIGINT, SIG_IGN);
    signal(SIGPIPE, SIG_IGN);
    int status = 0;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR) {
            perror("rusage-wrap: waitpid");
            return 126;
        }
    }
    struct rusage usage;
    getrusage(RUSAGE_CHILDREN, &usage);
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    FILE *out = fopen(argv[1], "w");
    if (out) {
        fprintf(out, "maxrss_kib=%ld user_s=%ld.%03ld sys_s=%ld.%03ld status=%d\n", usage.ru_maxrss,
                (long)usage.ru_utime.tv_sec, (long)usage.ru_utime.tv_usec / 1000, (long)usage.ru_stime.tv_sec,
                (long)usage.ru_stime.tv_usec / 1000, code);
        fclose(out);
    }
    return code;
}
