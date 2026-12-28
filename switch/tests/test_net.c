// Runs the network code of the system module against real connections, with
// strangers and paired computers at different addresses of this computer.
#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include "net.h"
#include "nxb_gate.h"

#undef NDEBUG

#define PC "127.0.0.2"
#define OTHER_PC "127.0.0.3"
#define STRANGER "127.0.0.4"

u64 now_seconds(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (u64)t.tv_sec;
}

void on_tick(void) {}

// Faults in the calls of the console, which runs in a thread of its own.
static _Thread_local bool g_is_console;
static atomic_int g_accept_error, g_poll_error, g_accept_failures, g_poll_failures;
static atomic_bool g_endless;
static atomic_int g_probing;

int __real_accept(int fd, struct sockaddr *addr, socklen_t *len);
int __wrap_accept(int fd, struct sockaddr *addr, socklen_t *len)
{
    if (g_is_console && g_accept_error != 0) {
        g_accept_failures++;
        errno = g_accept_error;
        return -1;
    }
    return __real_accept(fd, addr, len);
}

int __real_poll(struct pollfd *p, nfds_t n, int timeout);
int __wrap_poll(struct pollfd *p, nfds_t n, int timeout)
{
    // Only while there are other sockets than that of the connection.
    if (g_is_console && g_poll_error != 0 && n > 1) {
        g_poll_failures++;
        errno = g_poll_error;
        return -1;
    }
    return __real_poll(p, n, timeout);
}

ssize_t __real_send(int fd, const void *buf, size_t len, int flags);
ssize_t __wrap_send(int fd, const void *buf, size_t len, int flags)
{
    // A network so fast that the console never has to wait.
    if (g_is_console && g_endless) {
        usleep(100);
        return (ssize_t)len;
    }
    return __real_send(fd, buf, len, flags);
}

int __real_setsockopt(int fd, int level, int name, const void *value, socklen_t len);
int __wrap_setsockopt(int fd, int level, int name, const void *value, socklen_t len)
{
    if (g_is_console && level == SOL_SOCKET && name == SO_KEEPALIVE)
        g_probing++;
    return __real_setsockopt(fd, level, name, value, len);
}

// Lets in whoever sends "K", then sends everything back. "E" starts a transfer
// that goes on while g_endless is set.
static void *console(void *arg)
{
    (void)arg;
    g_is_console = true;
    for (;;) {
        NetConnection c;
        char b;
        if (!net_accept(&c, 20))
            continue;
        NxbSocket s = net_socket(&c);
        if (s.recv(s.ctx, &b, 1) == 1 && b == 'K') {
            net_trust(&c, 60);
            do {
                while (b == 'E' && g_endless)
                    assert(s.send(s.ctx, &b, 1) == 1);
                if (s.send(s.ctx, &b, 1) != 1)
                    break;
            } while (s.recv(s.ctx, &b, 1) == 1);
        }
        net_close(&c);
    }
    return NULL;
}

static struct sockaddr_in address(const char *ip, int port)
{
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons((uint16_t)port)};
    a.sin_addr.s_addr = inet_addr(ip);
    return a;
}

static int open_from(const char *ip, int type)
{
    struct sockaddr_in from = address(ip, 0), to = address("127.0.0.1", NET_PORT);
    struct timeval limit = {.tv_sec = 4};
    int fd = socket(AF_INET, type, 0);
    assert(fd >= 0 && bind(fd, (struct sockaddr *)&from, sizeof(from)) == 0);
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof(limit));
    for (int tries = 0; connect(fd, (struct sockaddr *)&to, sizeof(to)) != 0; tries++) {
        assert(tries < 100);
        usleep(20000);
    }
    return fd;
}

// Whether the console sends b back.
static bool echo(int fd, char b)
{
    char got = 0;
    return send(fd, &b, 1, MSG_NOSIGNAL) == 1 && recv(fd, &got, 1, 0) == 1 && got == b;
}

static bool is_answered(int fd)
{
    char buf[32];
    assert(send(fd, "NXBRIDGE-FIND-1", 16, 0) == 16);
    return recv(fd, buf, sizeof(buf), 0) == 16 && memcmp(buf, "NXBRIDGE-HERE-1", 16) == 0;
}

static void test_gate(void)
{
    NxbGate g = {0};
    // Nobody is known at first, not even address 0.
    assert(!nxb_gate_replaces(&g, 0, 0, 0));
    assert(!nxb_gate_replaces(&g, 1, 2, 2) && nxb_gate_replaces(&g, 1, 3, 2));
    nxb_gate_trust(&g, 1);
    assert(nxb_gate_replaces(&g, 2, 0, 1));
    assert(!nxb_gate_replaces(&g, 1, 100, 2));
    // The oldest is forgotten, and one that comes back takes no more room.
    for (uint32_t a = 2; a <= NXB_GATE_KNOWN; a++)
        nxb_gate_trust(&g, a);
    nxb_gate_trust(&g, 1);
    assert(nxb_gate_replaces(&g, 100, 0, 1));
    nxb_gate_trust(&g, 50);
    assert(!nxb_gate_replaces(&g, 100, 0, 1) && nxb_gate_replaces(&g, 100, 0, 50));
}

int main(void)
{
    pthread_t thread;
    test_gate();
    assert(net_init() && pthread_create(&thread, NULL, console, NULL) == 0);

    // A stranger who says nothing occupies the login. A computer that has
    // never been here has to wait a little.
    int stranger = open_from(STRANGER, SOCK_STREAM);
    sleep(4);
    int pc = open_from(PC, SOCK_STREAM);
    assert(echo(pc, 'K'));
    close(stranger);

    // The console notices by itself when a computer has gone.
    assert(g_probing == 1);

    // Nobody can end its connection, however long it is silent, and not from
    // the same address either.
    int waiting[3];
    const char *from[3] = {STRANGER, OTHER_PC, PC};
    for (int i = 0; i < 3; i++)
        waiting[i] = open_from(from[i], SOCK_STREAM);
    sleep(5);
    assert(echo(pc, 'a'));

    // Neither can trouble with the other sockets.
    g_accept_error = EMFILE;
    g_poll_error = ENOBUFS;
    sleep(2);
    assert(echo(pc, 'a') && g_poll_failures > 0);
    g_poll_error = 0;
    sleep(2);
    assert(echo(pc, 'a'));
    g_accept_error = 0;

    // The console can be found meanwhile, but does not answer without limit.
    int finder = open_from(OTHER_PC, SOCK_DGRAM);
    assert(is_answered(finder));
    assert(echo(pc, 'b'));
    struct timeval limit = {.tv_usec = 100000};
    setsockopt(finder, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof(limit));
    int answers = 0;
    for (int i = 0; i < 100; i++)
        assert(send(finder, "NXBRIDGE-FIND-1", 16, 0) == 16);
    for (char buf[32]; recv(finder, buf, sizeof(buf), 0) == 16;)
        answers++;
    assert(answers >= 1 && answers <= 20);
    assert(echo(pc, 'c'));

    // It is also found during a transfer that never waits for the network.
    sleep(1);
    limit = (struct timeval){.tv_sec = 1};
    setsockopt(finder, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof(limit));
    g_endless = true;
    assert(send(pc, "E", 1, 0) == 1);
    usleep(200000);
    for (int i = 0; i < 5; i++)
        assert(is_answered(finder));
    g_endless = false;
    char end;
    assert(recv(pc, &end, 1, 0) == 1 && echo(pc, 'c'));

    // Once it is gone, the next one from its address is served, also if
    // strangers were there first.
    close(pc);
    assert(echo(waiting[2], 'K') && echo(waiting[2], 'd'));
    for (int i = 0; i < 3; i++)
        close(waiting[i]);

    // A login survives trouble with accepting others.
    pc = open_from(PC, SOCK_STREAM);
    usleep(200000);
    g_accept_error = EMFILE;
    stranger = open_from(STRANGER, SOCK_STREAM);
    usleep(200000);
    assert(g_accept_failures > 0 && echo(pc, 'K'));
    g_accept_error = 0;
    close(pc);
    close(stranger);

    // From now on it does not have to wait for strangers at all.
    for (int i = 0; i < 5; i++) {
        stranger = open_from(STRANGER, SOCK_STREAM);
        usleep(100000);
        u64 before = now_seconds();
        pc = open_from(PC, SOCK_STREAM);
        assert(echo(pc, 'K') && now_seconds() - before <= 1);
        close(pc);
        close(stranger);
    }
    puts("net: ok");
    return 0;
}
