// Runs the network code of the system module against real connections, with
// strangers and paired computers at different addresses of this computer.
#include <arpa/inet.h>
#include <assert.h>
#include <pthread.h>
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

// Lets in whoever sends "K", then sends everything back.
static void *console(void *arg)
{
    (void)arg;
    for (;;) {
        NetConnection c;
        char b;
        if (!net_accept(&c, 20))
            continue;
        NxbSocket s = net_socket(&c);
        if (s.recv(s.ctx, &b, 1) == 1 && b == 'K') {
            net_trust(&c, 60);
            do {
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
    assert(!nxb_gate_replaces(&g, 0, false, 0, 0));
    assert(!nxb_gate_replaces(&g, 1, false, 2, 2) && nxb_gate_replaces(&g, 1, false, 3, 2));
    nxb_gate_trust(&g, 1);
    assert(nxb_gate_replaces(&g, 2, false, 0, 1));
    assert(!nxb_gate_replaces(&g, 1, false, 100, 2));
    assert(!nxb_gate_replaces(&g, 1, true, 100, 2));
    assert(!nxb_gate_replaces(&g, 1, true, 2, 1) && nxb_gate_replaces(&g, 1, true, 3, 1));
    // The oldest is forgotten, and one that comes back takes no more room.
    for (uint32_t a = 2; a <= NXB_GATE_KNOWN; a++)
        nxb_gate_trust(&g, a);
    nxb_gate_trust(&g, 1);
    assert(nxb_gate_replaces(&g, 100, false, 0, 1));
    nxb_gate_trust(&g, 50);
    assert(!nxb_gate_replaces(&g, 100, false, 0, 1) && nxb_gate_replaces(&g, 100, false, 0, 50));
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

    // Strangers cannot end its connection, however long it is silent.
    for (int i = 0; i < 12; i++) {
        stranger = open_from(i % 2 ? STRANGER : OTHER_PC, SOCK_STREAM);
        usleep(400000);
        close(stranger);
    }
    assert(echo(pc, 'a'));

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

    // The same computer can come back without having closed the old one.
    sleep(4);
    int again = open_from(PC, SOCK_STREAM);
    assert(echo(again, 'K') && echo(again, 'd'));
    assert(!echo(pc, 'e'));
    close(pc);
    close(again);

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
