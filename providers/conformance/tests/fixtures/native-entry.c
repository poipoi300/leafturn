/* The installed plugin probes only fixtures that the test prepares for it. */
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static const unsigned char reply[] = {
#include "hello-ack.inc"
};

static int fail(const char *message) {
    write(STDERR_FILENO, message, strlen(message));
    write(STDERR_FILENO, "\n", 1);
    return 1;
}

extern char **environ;

int main(int argc, char **argv) {
    if (argc != 1 || strcmp(argv[0], "leafturn-plugin") != 0)
        return fail("unexpected worker arguments");
    if (environ[0] == NULL || strcmp(environ[0], "LT_WORKER_FD=3") != 0 ||
        environ[1] != NULL)
        return fail("unexpected worker environment");

    struct stat statbuf;
    if (fstat(STDIN_FILENO, &statbuf) != 0 || !S_ISCHR(statbuf.st_mode) ||
        fstat(STDOUT_FILENO, &statbuf) != 0 || !S_ISCHR(statbuf.st_mode) ||
        fstat(STDERR_FILENO, &statbuf) != 0 || !S_ISFIFO(statbuf.st_mode) ||
        fstat(3, &statbuf) != 0 || !S_ISSOCK(statbuf.st_mode))
        return fail("stdio or the protocol descriptor has the wrong file type");
    if (open("sentinel", O_RDONLY) != -1 || errno != EACCES)
        return fail("Landlock did not deny read of sentinel");
    if (open("sentinel", O_WRONLY) != -1 || errno != EPERM)
        return fail("seccomp did not deny write access to sentinel");

    if (fstat(123, &statbuf) != -1 || errno != EBADF)
        return fail("inherited test descriptor");
    if (socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0) != -1 || errno != EPERM)
        return fail("socket creation was not denied");

    const rlim_t ceiling = 512UL << 20;
    struct rlimit limit;
    if (getrlimit(RLIMIT_AS, &limit) != 0 ||
        limit.rlim_cur != ceiling || limit.rlim_max != ceiling)
        return fail("granted address-space cap is missing");
    if (mmap(NULL, ceiling + 1, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) != MAP_FAILED ||
        errno != ENOMEM)
        return fail("mapping over the address-space cap was not denied");

    /* Report no self-confinement. The host supplies its own confinement record. */
    char input[64];
    if (read(3, input, sizeof(input)) <= 0 || write(3, reply, sizeof(reply)) != sizeof(reply))
        return fail("hello exchange failed");
    while (read(3, input, sizeof(input)) > 0) {
    }
    return 0;
}
