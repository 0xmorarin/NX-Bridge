#include "net.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <string.h>
#include <switch.h>
#include <sys/socket.h>
#include <unistd.h>

#include "nxb_gate.h"

#define POLL_MS 1000
#define ACCEPT_POLL_MS 5000
// Keeps a flood of connections or questions from using up the processor.
#define FLOOD_PAUSE_MS 20
#define ANSWERS_PER_SECOND 10

// Both have the same length, including the final 0, so that nobody can use the
// console to send more than they sent themselves. The answer proves nothing.
// Whether this is the right console shows when connecting.
static const char QUESTION[16] = "NXBRIDGE-FIND-1";
static const char ANSWER[16] = "NXBRIDGE-HERE-1";

static int g_listen = -1;
// Only a convenience, -1 if it could not be opened.
static int g_discovery = -1;
static NxbGate g_gate;
// A connection that replaces the current one, or -1.
static int g_next = -1;
static u32 g_next_addr;

bool net_init(void)
{
    static const SocketInitConfig config = {
        .tcp_tx_buf_size = 0x8000,
        .tcp_rx_buf_size = 0x4000,
        .tcp_tx_buf_max_size = 0x10000,
        .tcp_rx_buf_max_size = 0x8000,
        .udp_tx_buf_size = 0x2400,
        .udp_rx_buf_size = 0xA500,
        .sb_efficiency = 1,
        .num_bsd_sessions = 1,
        .bsd_service_type = BsdServiceType_User,
    };
    if (R_FAILED(smInitialize()))
        return false;
    Result rc = socketInitialize(&config);
    smExit();
    return R_SUCCEEDED(rc);
}

void net_reset(void)
{
    if (g_listen >= 0)
        close(g_listen);
    if (g_discovery >= 0)
        close(g_discovery);
    if (g_next >= 0)
        close(g_next);
    g_listen = g_discovery = g_next = -1;
}

static bool set_nonblocking(int fd)
{
    int flags = fcntl(fd, F_GETFL, 0);
    return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

// Returns a socket bound to the port, or -1.
static int open_port(int type)
{
    const struct sockaddr_in addr = {
        .sin_family = AF_INET,
        .sin_port = htons(NET_PORT),
        .sin_addr.s_addr = htonl(INADDR_ANY),
    };
    int on = 1;
    int fd = socket(AF_INET, type, 0);

    if (fd < 0)
        return -1;
    if (type == SOCK_STREAM)
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on));
    if (bind(fd, (const struct sockaddr *)&addr, sizeof(addr)) != 0 || !set_nonblocking(fd) ||
        (type == SOCK_STREAM && listen(fd, 1) != 0)) {
        close(fd);
        return -1;
    }
    return fd;
}

static bool start_listening(void)
{
    if (g_listen < 0)
        g_listen = open_port(SOCK_STREAM);
    if (g_listen >= 0 && g_discovery < 0)
        g_discovery = open_port(SOCK_DGRAM);
    return g_listen >= 0;
}

// Returns the socket to wait for questions on, or -1 if there were enough of
// them for now.
static u64 g_answer_second;
static unsigned g_answers;

static int discovery_socket(void)
{
    u64 now = now_seconds();
    if (now != g_answer_second) {
        g_answer_second = now;
        g_answers = 0;
    }
    return g_answers < ANSWERS_PER_SECOND ? g_discovery : -1;
}

static void answer_question(void)
{
    // One more than expected, to notice longer ones.
    char buf[sizeof(QUESTION) + 1];
    struct sockaddr_in from;
    socklen_t from_len = sizeof(from);

    g_answers++;
    ssize_t n = recvfrom(g_discovery, buf, sizeof(buf), 0, (struct sockaddr *)&from, &from_len);
    if (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK) {
        // Opened again before the next connection.
        close(g_discovery);
        g_discovery = -1;
        return;
    }
    if (n == sizeof(QUESTION) && memcmp(buf, QUESTION, sizeof(QUESTION)) == 0)
        sendto(g_discovery, ANSWER, sizeof(ANSWER), 0, (const struct sockaddr *)&from, from_len);
}

static int accept_from(u32 *addr)
{
    struct sockaddr_in from = {0};
    socklen_t from_len = sizeof(from);

    int fd = accept(g_listen, (struct sockaddr *)&from, &from_len);
    *addr = from.sin_addr.s_addr;
    if (fd >= 0 && !set_nonblocking(fd)) {
        close(fd);
        errno = EAGAIN;
        return -1;
    }
    return fd;
}

bool net_accept(NetConnection *c, u64 login_limit)
{
    int on = 1;
    int fd = g_next;
    u32 addr = g_next_addr;

    g_next = -1;
    if (fd < 0) {
        if (!start_listening()) {
            svcSleepThread(ACCEPT_POLL_MS * 1000000LL);
            return false;
        }
        struct pollfd p[2] = {{.fd = g_listen, .events = POLLIN}, {.fd = discovery_socket(), .events = POLLIN}};
        // Not all systems ignore negative ones. A shorter wait lets questions
        // be answered again soon.
        int n = poll(p, p[1].fd >= 0 ? 2 : 1, p[1].fd >= 0 ? ACCEPT_POLL_MS : POLL_MS);
        if (n == 0)
            return false;
        if (n > 0 && p[0].revents == 0) {
            answer_question();
            svcSleepThread(FLOOD_PAUSE_MS * 1000000LL);
            return false;
        }
        fd = n > 0 && (p[0].revents & POLLIN) != 0 ? accept_from(&addr) : -1;
        if (fd < 0) {
            // The peer may be gone already, or the network has changed.
            net_reset();
            svcSleepThread(POLL_MS * 1000000LL);
            return false;
        }
    }
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
    u64 now = now_seconds();
    *c = (NetConnection){.fd = fd, .addr = addr, .deadline = now + login_limit, .last_active = now};
    return true;
}

void net_trust(NetConnection *c, u64 idle_limit)
{
    nxb_gate_trust(&g_gate, c->addr);
    c->idle_limit = idle_limit;
    c->last_active = now_seconds();
    c->deadline = c->last_active + idle_limit;
}

void net_close(NetConnection *c)
{
    close(c->fd);
    c->fd = -1;
}

static void mark_active(NetConnection *c)
{
    if (c->idle_limit != 0) {
        c->last_active = now_seconds();
        c->deadline = c->last_active + c->idle_limit;
    }
}

// Looks at a new connection while there is another one, which has to end if this
// returns true.
static bool is_replaced(const NetConnection *c)
{
    u32 addr;
    int fd = accept_from(&addr);

    if (fd < 0)
        return errno != EAGAIN && errno != EWOULDBLOCK && errno != ECONNABORTED;
    if (nxb_gate_replaces(&g_gate, c->addr, c->idle_limit != 0, now_seconds() - c->last_active, addr)) {
        g_next = fd;
        g_next_addr = addr;
        return true;
    }
    close(fd);
    svcSleepThread(FLOOD_PAUSE_MS * 1000000LL);
    return false;
}

// Waits until the socket may be used again. Returns false to give up.
static bool wait_for(NetConnection *c, short events)
{
    for (;;) {
        // After sleep mode or a long stall, the computer has to start over.
        if (g_listen < 0)
            return false;
        struct pollfd p[3] = {{.fd = c->fd, .events = events}};
        int count = 1, listening = 0, discovery = 0;
        // Before that, nothing can replace a computer that has logged in.
        if (c->idle_limit == 0 || now_seconds() - c->last_active >= NXB_GATE_SILENCE_SECONDS) {
            listening = count++;
            p[listening] = (struct pollfd){.fd = g_listen, .events = POLLIN};
        }
        if (discovery_socket() >= 0) {
            discovery = count++;
            p[discovery] = (struct pollfd){.fd = g_discovery, .events = POLLIN};
        }
        int n = poll(p, (nfds_t)count, POLL_MS);
        on_tick();
        if (n < 0 || g_listen < 0 || now_seconds() >= c->deadline)
            return false;
        if (discovery != 0 && p[discovery].revents != 0)
            answer_question();
        if (p[0].revents != 0)
            return true;
        if (listening != 0 && p[listening].revents != 0 &&
            ((p[listening].revents & POLLIN) == 0 || is_replaced(c)))
            return false;
    }
}

static int socket_recv(void *ctx, void *buf, size_t len)
{
    NetConnection *c = ctx;
    on_tick();
    for (;;) {
        // Also ends a login that sends its data in tiny pieces.
        if (now_seconds() >= c->deadline)
            return -1;
        ssize_t n = recv(c->fd, buf, len, 0);
        if (n > 0)
            mark_active(c);
        if (n >= 0)
            return (int)n;
        if (errno != EAGAIN && errno != EWOULDBLOCK)
            return -1;
        if (!wait_for(c, POLLIN))
            return -1;
    }
}

static int socket_send(void *ctx, const void *buf, size_t len)
{
    NetConnection *c = ctx;
    on_tick();
    for (;;) {
        if (now_seconds() >= c->deadline)
            return -1;
        ssize_t n = send(c->fd, buf, len, 0);
        if (n > 0)
            mark_active(c);
        if (n >= 0)
            return (int)n;
        if (errno != EAGAIN && errno != EWOULDBLOCK)
            return -1;
        if (!wait_for(c, POLLOUT))
            return -1;
    }
}

NxbSocket net_socket(NetConnection *c)
{
    return (NxbSocket){c, socket_recv, socket_send};
}
