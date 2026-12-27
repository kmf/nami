#include <stdio.h>
#include <zlib.h>
const char *where(void);
int main(void) {
  printf("hello from %s, zlib %s\n", where(), zlibVersion());
  return 0;
}
