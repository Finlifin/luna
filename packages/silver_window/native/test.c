#include "wayland.c"
#include <assert.h>
#include <stdio.h>
int main(void) {
  Window *w = sw_open("Silver native test", 484, 728);
  assert(w);
  for (int i = 0; i < 4; i++) {
    Event e;
    while (sw_poll(w, &e))
      assert(!w->closed);
    while (!sw_ready(w)) {
      sw_wait(w, 100);
      while (sw_poll(w, &e))
        assert(!w->closed);
    }
    printf("%dx%d @ %d/120\n", sw_width(w), sw_height(w), sw_scale(w));
    size_t n = (size_t)sw_width(w) * sw_height(w);
    uint32_t *pixels = calloc(n, 4);
    assert(pixels);
    pixels[0] = 0xffc6ed76;
    assert(!sw_present(w, (const uint8_t *)pixels, 0, 0, 0));
    assert(
        sw_present(w, (const uint8_t *)pixels, sw_width(w), sw_height(w), 0));
    free(pixels);
    assert(!sw_ready(w));
  }
  sw_close(w);
}
