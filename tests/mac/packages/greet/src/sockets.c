/* A build's tests with sockets: a Unix one in the build's folder, and TCP on 127.0.0.1. */
#include <arpa/inet.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static int talk(int domain, struct sockaddr *at, socklen_t len, const char *what) {
  int s = socket(domain, SOCK_STREAM, 0), c = socket(domain, SOCK_STREAM, 0);
  if (bind(s, at, len) || listen(s, 1) || getsockname(s, at, &len) || connect(c, at, len)) {
    perror(what);
    return 1;
  }
  printf("%s: connected\n", what);
  return 0;
}

int main(void) {
  struct sockaddr_un un = {.sun_family = AF_UNIX, .sun_path = "greet.sock"};
  struct sockaddr_in in = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  return talk(AF_UNIX, (struct sockaddr *)&un, sizeof un, "a Unix socket") + talk(AF_INET, (struct sockaddr *)&in, sizeof in, "127.0.0.1");
}
