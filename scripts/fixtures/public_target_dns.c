/* Test-only resolver/socket fixture, loaded into smoke-test subprocesses.
 * It never changes Gottem's production DNS or public-address validation.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <netdb.h>
#include <string.h>
#include <sys/socket.h>

typedef int (*getaddrinfo_fn)(const char *, const char *,
                              const struct addrinfo *, struct addrinfo **);
typedef int (*connect_fn)(int, const struct sockaddr *, socklen_t);

int getaddrinfo(const char *node, const char *service,
                const struct addrinfo *hints, struct addrinfo **result) {
    getaddrinfo_fn next = (getaddrinfo_fn)dlsym(RTLD_NEXT, "getaddrinfo");
    if (next == NULL) {
        errno = ENOSYS;
        return EAI_SYSTEM;
    }
    /* This address is a simulated public DNS answer, never a connection target.
     * All fixture provider endpoints are literal 127.0.0.1 addresses.
     */
    const char *address = node;
    if (node != NULL && strcmp(node, "example.com") == 0) {
        address = "93.184.216.34";
    }
    struct addrinfo numeric = {0};
    if (hints != NULL) {
        numeric = *hints;
    }
    /* Other names fail without consulting DNS/NSS. Numeric loopback endpoints
     * still work, and the real allocator/freeaddrinfo implementation is used.
     */
    numeric.ai_flags |= AI_NUMERICHOST | AI_NUMERICSERV;
    return next(address, service, &numeric, result);
}

int connect(int fd, const struct sockaddr *address, socklen_t length) {
    /* Fail closed if a regression attempts to fetch the simulated target or a
     * real provider. Only the local fixture server may receive TCP requests.
     */
    if (address != NULL && length >= sizeof(sa_family_t)) {
        if (address->sa_family == AF_INET && length >= sizeof(struct sockaddr_in)) {
            const struct sockaddr_in *ipv4 = (const struct sockaddr_in *)address;
            if (ipv4->sin_addr.s_addr != htonl(INADDR_LOOPBACK)) {
                errno = EACCES;
                return -1;
            }
        } else if (address->sa_family == AF_INET6 && length >= sizeof(struct sockaddr_in6)) {
            const struct sockaddr_in6 *ipv6 = (const struct sockaddr_in6 *)address;
            if (!IN6_IS_ADDR_LOOPBACK(&ipv6->sin6_addr)) {
                errno = EACCES;
                return -1;
            }
        } else if (address->sa_family != AF_UNIX) {
            errno = EACCES;
            return -1;
        }
    }
    connect_fn next = (connect_fn)dlsym(RTLD_NEXT, "connect");
    if (next == NULL) {
        errno = ENOSYS;
        return -1;
    }
    return next(fd, address, length);
}
