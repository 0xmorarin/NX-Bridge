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

#define POLL_MS 1000
#define ACCEPT_POLL_MS 5000
// A new connection may replace one that has been silent for this long. A
// computer that lost its connection would otherwise have to wait.
#define REPLACE_SECONDS 3

static int g_listen = -1;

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
    g_listen = -1;
}

static bool set_nonblocking(int fd)
{
    int flags = fcntl(fd, F_GETFL, 0);
    return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

static bool start_listening(void)
{
    const struct sockaddr_in addr = {
        .sin_family = AF_INET,
        .sin_port = htons(NET_PORT),
        .sin_addr.s_addr = htonl(INADDR_ANY),
    };
    int on = 1;

    if (g_listen >= 0)
        return true;
    g_listen = socket(AF_INET, SOCK_STREAM, 0);
    if (g_listen < 0)
        return false;
    setsockopt(g_listen, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on));
    if (bind(g_listen, (const struct sockaddr *)&addr, sizeof(addr)) != 0 || listen(g_listen, 1) != 0 ||
        !set_nonblocking(g_listen)) {
        net_reset();
        return false;
    }
    return true;
}

bool net_accept(NetConnection *c, u64 login_limit)
{
    int on = 1;

    if (!start_listening()) {
        svcSleepThread(ACCEPT_POLL_MS * 1000000LL);
        return false;
    }
    struct pollfd p = {.fd = g_listen, .events = POLLIN};
    int n = poll(&p, 1, ACCEPT_POLL_MS);
    if (n == 0)
        return false;
    int fd = n > 0 && (p.revents & POLLIN) != 0 ? accept(g_listen, NULL, NULL) : -1;
    if (fd < 0) {
        // The peer may be gone already, or the network has changed.
        net_reset();
        svcSleepThread(POLL_MS * 1000000LL);
        return false;
    }
    if (!set_nonblocking(fd)) {
        close(fd);
        return false;
    }
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
    u64 now = now_seconds();
    *c = (NetConnection){.fd = fd, .deadline = now + login_limit, .last_active = now};
    return true;
}

void net_trust(NetConnection *c, u64 idle_limit)
{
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

// Waits until the socket may be used again. Returns false to give up.
static bool wait_for(NetConnection *c, short events)
{
    for (;;) {
        struct pollfd p[2] = {{.fd = c->fd, .events = events}, {.fd = g_listen, .events = POLLIN}};
        // After sleep mode or a long stall, the computer has to start over.
        if (g_listen < 0)
            return false;
        // Another connection is of interest only after some silence.
        bool silent = now_seconds() - c->last_active >= REPLACE_SECONDS;
        int n = poll(p, silent ? 2 : 1, POLL_MS);
        on_tick();
        if (n < 0 || now_seconds() >= c->deadline)
            return false;
        if (p[0].revents != 0)
            return true;
        if (n > 0)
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
