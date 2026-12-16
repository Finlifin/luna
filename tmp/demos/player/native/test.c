#include "player.c"
#include <assert.h>
#include <poll.h>
#include <sys/eventfd.h>

static void wait_publication(int fd) {
  struct pollfd wake = {fd, POLLIN, 0};
  assert(poll(&wake, 1, 3000) == 1);
  uint64_t count;
  assert(read(fd, &count, sizeof count) == sizeof count && count);
}

int main(int argc, char **argv) {
  assert(argc == 2);
  Player *p = player_open(argv[1]);
  assert(p);
  SilverDmaFrame a = {0}, b = {0};
  int fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  assert(fd >= 0 && !player_subscribe(p, -1) && player_subscribe(p, fd));
  wait_publication(fd);
  assert(player_pending(p, 0, 0));
  assert(acquire(p, 0, &a) == 1);
  assert(a.serial && a.planes[0].fd >= 0 && a.planes[1].fd >= 0);
  printf("frame %ux%u, surface %ux%u, %u bit, modifier %llx, pitches %u %u, "
         "offset %u\n",
         a.visible_w, a.visible_h, a.width, a.height, a.bits,
         (unsigned long long)a.planes[0].modifier, a.planes[0].pitch,
         a.planes[1].pitch, a.planes[1].offset);
  player_toggle(p);
  uint64_t at = player_position(p), serial = player_serial(p);
  assert(!player_pending(p, serial, 1));
  // Reattaching after publication must surface the retained frame once.
  assert(player_subscribe(p, fd));
  wait_publication(fd);
  struct pollfd wake = {fd, POLLIN, 0};
  assert(poll(&wake, 1, 90) == 0);
  assert(at == player_position(p) && player_state(p) == 1);
  player_seek(p, 1000);
  wait_publication(fd);
  assert(player_pending(p, serial, 1));
  assert(acquire(p, serial, &b) == 1 && player_position(p) == 1000);
  player_toggle(p);
  av_usleep(200000);
  assert(player_serial(p) > b.serial);
  player_seek(p, player_length(p) - 150);
  while (player_state(p) != 2)
    wait_publication(fd);
  assert(player_pending(p, player_serial(p), 0));
  assert(player_state(p) == 2 && !player_waiting(p));
  assert(player_position(p) == player_length(p));
  player_toggle(p);
  for (int i = 0; i < 300 && player_waiting(p); i++)
    av_usleep(10000);
  assert(!player_waiting(p) && player_state(p) == 0 &&
         player_position(p) < 1000);
  a.release(a.lease);
  b.release(b.lease);
  close(fd);
  player_close(p);
  puts("held frame, pause, seek, resume, EOF, replay, shutdown OK");
}
