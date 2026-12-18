#include "wayland.c"
#include <assert.h>
#include <stdio.h>
int main(void) {
  Window *w = sw_open("Silver native test", 484, 728);
  assert(w);
  assert(cursor_size(NULL) == 24 && cursor_size("") == 24);
  assert(cursor_size("48") == 48 && cursor_size("0") == 24);
  assert(cursor_size("42px") == 24 && cursor_size("-1") == 24);
  assert(cursor_size("999999999999999999999") == 24);
  int size = cursor_size(getenv("XCURSOR_SIZE"));
  struct wl_cursor_image *arrow =
      cursor_image(w, getenv("XCURSOR_THEME"), size);
  assert(arrow && wl_cursor_image_get_buffer(arrow));
  assert(arrow->hotspot_x < arrow->width && arrow->hotspot_y < arrow->height);
  assert(cursor_image(w, getenv("XCURSOR_THEME"), size) == arrow);
  int scaled = pixels(size, 168);
  arrow = cursor_image(w, getenv("XCURSOR_THEME"), scaled);
  assert(arrow && wl_cursor_image_get_buffer(arrow) && w->theme_size == scaled);
  printf("cursor %s: request %d, image %ux%u, hotspot %u,%u\n",
         getenv("XCURSOR_THEME") ? getenv("XCURSOR_THEME") : "default",
         scaled, arrow->width, arrow->height, arrow->hotspot_x, arrow->hotspot_y);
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
  // A declined close must leave the compositor and frame path usable.
  Event e;
  while (sw_poll(w, &e))
    assert(!w->closed);
  close_window(w, w->top);
  assert(sw_poll(w, &e) == 1 && !w->closed);
  assert(sw_poll(w, &e) != 1);
  emit(w, 4, 0, 0, 0, "continue");
  close_window(w, w->top);
  assert(sw_poll(w, &e) == 4 && !strcmp(e.text, "continue"));
  assert(sw_poll(w, &e) == 1);
  w->closed = true;
  assert(sw_poll(w, &e) == 12);
  assert(sw_poll(w, &e) == 0);
  sw_close(w);

  // Opt in on a hardware-capable Wayland compositor.
  if (getenv("SILVER_VULKAN_TEST") || getenv("SILVER_WEBGPU_TEST")) {
    w = sw_open("Silver GPU test", 320, 180);
    assert(w);
    bool web = getenv("SILVER_WEBGPU_TEST") != NULL;
    Gpu *gpu = web ? sw_webgpu_open(w) : sw_gpu_open(w);
    assert(gpu && sw_gpu_active(w) == !web);
    assert((web ? sw_gpu_open(w) : sw_webgpu_open(w)) == NULL);
    uint32_t data[36] = {0}, color[4] = {0};
    uint8_t mask[12] = {0};
    const AtlasRegion regions[] = {{1, 1, 2, 2, 0}, {1, 0, 1, 2, 1}};
    float quad[24] = {8, 8, 100, 60, 0, 0, 0, 0, 0.3f, 0.6f, 0.9f, 1,
                      0, 0, 0,   0,  0, 0, 0, 0, 0,    0,    320,  180};
    memcpy(data, quad, sizeof quad);
    for (int i = 0; i < 6; i++) {
      while (sw_poll(w, &e))
        assert(!w->closed);
      while (!sw_ready(w)) {
        sw_wait(w, 100);
        while (sw_poll(w, &e))
          assert(!w->closed);
      }
      // Both slots start empty, then one skips a mask-only update. Reuse
      // the entry count across a replacement and a generation change.
      if (i == 2)
        mask[5] = mask[6] = mask[9] = mask[10] = 0xff;
      if (i == 3)
        color[1] = color[3] = 0xff001122;
      if (i >= 4)
        mask[5] = i;
      GpuFrame frame = {.instances = data,
                        .count = 1,
                        .width = sw_width(w),
                        .height = sw_height(w),
                        .mask = mask,
                        .color = color,
                        .mask_w = 4,
                        .mask_h = 3,
                        .color_w = 2,
                        .color_h = 2,
                        .atlas_id = i == 4 ? 2 : 1,
                        .generation = i == 5,
                        .entries = i < 2 ? 0 : i == 2 ? 1 : 2,
                        .regions = regions,
                        .clear = {0, 0, 0, 1}};
      if (i % 2 == 0)
        assert(sw_gpu_wait(gpu));
      assert(sw_gpu_draw_v2(gpu, &frame));
      if (!web) {
        Flight *slot = &gpu->flights[gpu->slot];
        assert(!memcmp(slot->data[1].map, mask, sizeof mask));
        assert(!memcmp(slot->data[2].map, color, sizeof color));
      }
      assert(gpu->pending);
      if (gpu->tick)
        assert(!sw_gpu_present(gpu) && gpu->pending);
      assert(sw_gpu_wait(gpu));
      assert(sw_gpu_present(gpu));
      assert(!gpu->pending);
    }
    assert(gpu->frames == 6);
    // Force a pending callback with no future surface commit. Stopping
    // must not depend on the compositor scheduling another visible frame.
    if (gpu->tick) wl_callback_destroy(gpu->tick);
    gpu->tick = wl_surface_frame(gpu->wrapped);
    wl_callback_add_listener(gpu->tick, &tick_listener, gpu);
    sw_gpu_interrupt(gpu);
    assert(!sw_gpu_wait(gpu));
    sw_close(w);
  }
}
