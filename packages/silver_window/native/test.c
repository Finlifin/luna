// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#include "wayland.c"
#include <assert.h>
#include <fontconfig/fontconfig.h>
#include <stdio.h>

static void test_caption_input(void) {
  Window w = {.w = 400, .h = 300, .scale = 168};
  w.caption.height = CAPTION_HEIGHT;
  assert(caption_hit(&w, 378, 18) == CAPTION_CLOSE);
  assert(caption_hit(&w, 334, 18) == CAPTION_ZOOM);
  assert(caption_hit(&w, 290, 18) == CAPTION_MIN);
  assert(!caption_hit(&w, 180, 18) && !caption_hit(&w, 399, 36));
  assert(resize_edge(&w, true, 1, 1) == XDG_TOPLEVEL_RESIZE_EDGE_TOP_LEFT);
  assert(resize_edge(&w, false, 399, 299) ==
         XDG_TOPLEVEL_RESIZE_EDGE_BOTTOM_RIGHT);
  assert(!resize_edge(&w, false, 50, 0));
  w.caption.maximized = true;
  assert(!resize_edge(&w, true, 1, 1));
  caption_motion(&w, true, 378, 18);
  assert(caption_button(&w, true, 0, 100, 272, true));
  caption_motion(&w, true, 334, 18);
  assert(caption_button(&w, true, 0, 101, 272, false));
  assert(!w.count && !w.caption.down);
  caption_motion(&w, true, 378, 18);
  assert(caption_button(&w, true, 0, 110, 272, true));
  assert(caption_button(&w, true, 0, 111, 272, false));
  assert(w.count == 1 && w.queue[w.head].kind == 1 && !w.closed);
}

static void test_caption_surface(void) {
  Window *w = sw_open_mode("Silver caption", 420, 300, DECOR_CLIENT);
  assert(w);
  CaptionInfo ci;
  if (w->caption.client && w->caption.manager) {
    assert(sw_caption_info(w, &ci, 0));
    assert(ci.width == sw_width(w) && ci.height == pixels(36, w->scale));
    assert(!strcmp(ci.title, "Silver caption"));
    uint8_t *data = calloc((size_t)ci.width * ci.height, 4);
    assert(data && !sw_caption_present(w, data, ci.width - 1, ci.height));
    assert(sw_caption_present(w, data, ci.width, ci.height));
    free(data);
    assert(!sw_caption_info(w, &ci, 0));
    sw_title(w, "New title");
    assert(sw_caption_info(w, &ci, 0) && !strcmp(ci.title, "New title"));
    int width = w->w, height = w->h;
    w->caption.next_fullscreen = true;
    w->next_w = 900;
    w->next_h = 600;
    caption_configure(w);
    assert(!sw_caption_info(w, &ci, 1) && w->h == 600);
    w->caption.next_fullscreen = false;
    w->next_w = w->next_h = 0;
    caption_configure(w);
    assert(w->w == width && w->h == height && sw_caption_info(w, &ci, 0));
    decoration(w, NULL, ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
    caption_configure(w);
  }
  assert(!w->caption.height && !sw_caption_info(w, &ci, 1));
  sw_close(w);
}

static void test_transfers(void) {
  Window w = {0};
  for (int i = 0; i < TRANSFERS; i++) w.transfers[i].fd = -1;
  int fd[2];
  assert(!pipe2(fd, O_CLOEXEC | O_NONBLOCK));
  const size_t n = 2 * 1024 * 1024 + 17;
  w.copy = malloc(n + 1);
  assert(w.copy);
  memset(w.copy, 'a', n);
  w.copy[n] = 0;
  send_copy(&w, NULL, mime, fd[1]);
  w.copy[0] = 'z';
  Transfer *r = &w.transfers[0], *s = &w.transfers[2];
  r->fd = fd[0];
  r->event = PASTE_READY;
  assert(s->fd >= 0);
  while (r->fd >= 0) {
    advance_transfer(&w, r);
    if (s->fd >= 0) advance_transfer(&w, s);
  }
  assert(w.count == 1 && w.queue[0].kind == PASTE_READY);
  assert(strlen(w.queue[0].text) == n && w.queue[0].text[0] == 'a');
  assert(!pipe(fd));
  close(fd[0]);
  send_copy(&w, NULL, mime, fd[1]);
  assert(s->fd == -1);
  offer_files(&w, "# URI list\r\nfile:///tmp/a%20b.svg\r\nfile://remote/tmp/f\r\nhttps://example.com\r\n");
  assert(w.count == 2 && w.queue[1].kind == FILE_READY);
  assert(!strcmp(w.queue[1].text, "/tmp/a b.svg"));
  free(w.queue[0].text);
  free(w.queue[1].text);
  assert(!sw_drag(&w, "outside grab", 0));
  char *uri=drag_data("/tmp/one two#.svg", true);
  assert(uri && !strcmp(uri,"file:///tmp/one%20two%23.svg\r\n"));
  g_free(uri);
  assert(!pipe2(fd,O_CLOEXEC|O_NONBLOCK));
  w.drag_source=(struct wl_data_source*)&w;
  w.drag_payload=drag_data("拖放",false);
  send_copy(&w,w.drag_source,mime,fd[1]);
  drag_complete(&w,w.drag_source,true);
  assert(!w.drag_source && !w.drag_payload && w.queue[2].kind==DRAG_DONE);
  w.drop_x=24; w.drop_y=36;
  w.transfers[1]=(Transfer){.fd=fd[0],.event=DROP_TEXT};
  while (w.transfers[1].fd>=0) advance_transfer(&w,&w.transfers[1]);
  assert(w.count==4 && w.queue[3].kind==DROP_TEXT);
  assert(!strcmp(w.queue[3].text,"拖放") && w.copy[0]=='z');
  free(w.queue[3].text);
  free(w.copy);
}

int main(void) {
  test_transfers();
  GpuFrame plane = {.atlas_id = 10, .mask_w = 1024, .mask_h = 32,
                    .color_w = 64, .color_h = 4};
  AtlasCursor previous = atlas_cursor(&plane);
  assert(atlas_continues(previous, &plane));
  plane.mask_h *= 2;
  assert(!atlas_continues(previous, &plane));
  previous = atlas_cursor(&plane);
  plane.color_h *= 2;
  assert(!atlas_continues(previous, &plane));
  Window sample = {0};
  GVariantBuilder b;
  g_variant_builder_init(&b, G_VARIANT_TYPE_VARDICT);
  const char *uris[] = {"file://remote/tmp/no", "file:///tmp/a%20b.svg", NULL};
  g_variant_builder_add(&b, "{sv}", "uris", g_variant_new_strv(uris, -1));
  GVariant *reply = g_variant_ref_sink(g_variant_builder_end(&b));
  portal_response(&sample, reply, NULL, false);
  portal_response(&sample, reply, NULL, true);
  g_variant_unref(reply);
  GError *cancel = g_error_new_literal(G_IO_ERROR, G_IO_ERROR_CANCELLED, "cancelled");
  portal_response(&sample, NULL, cancel, false);
  g_error_free(cancel);
  portal_response(&sample, NULL, NULL, false);
  assert(sample.count == 4 && sample.queue[0].kind == FILE_READY);
  assert(!strcmp(sample.queue[0].text, "/tmp/a b.svg"));
  assert(sample.queue[1].kind == SAVE_READY && sample.queue[2].kind == FILE_CANCELLED);
  assert(sample.queue[3].kind == FILE_FAILED);
  free(sample.queue[0].text);
  free(sample.queue[1].text);
  Window ime = {0};
  preedit(&ime, NULL, "候选", 3, 6);
  commit(&ime, NULL, "已");
  delete_text(&ime, NULL, 2, 3);
  done(&ime, NULL, 1);
  assert(ime.count == 3 && ime.queue[0].kind == 11);
  assert(ime.queue[1].kind == 4 && !strcmp(ime.queue[1].text, "已"));
  assert(ime.queue[2].kind == 10 && !strcmp(ime.queue[2].text, "候选"));
  free(ime.queue[1].text);
  free(ime.queue[2].text);
  test_caption_input();
  test_caption_surface();
  Window *w = sw_open("Silver native test", 484, 728);
  assert(w && w->caption.mode == DECOR_CLIENT);
  if (w->caption.client && w->caption.manager)
    assert(w->caption.surface && w->caption.height && !w->caption.dirty);
  Window *hidden = sw_open_mode("Frameless", 200, 100, DECOR_HIDDEN);
  assert(hidden && !hidden->caption.surface && !hidden->caption.height);
  sw_close(hidden);
  Window *other = sw_open("Silver child", 320, 180);
  assert(other && !sw_parent(w, w, 0));
  if (w->exporter && other->importer)
    assert(sw_parent(other, w, other->dialogs != NULL));
  Window *pair[] = {w, other};
  Event ignored;
  while (sw_poll(w, &ignored)) {}
  while (sw_poll(other, &ignored)) {}
  uint64_t wake = 1;
  assert(write(other->wake_fd, &wake, sizeof wake) == sizeof wake);
  sw_wait_many(pair, 2, 50);
  assert(!w->closed && !other->closed);
  assert(read(other->wake_fd, &wake, sizeof wake) == -1 && errno == EAGAIN);
  assert(sw_parent(other, NULL, 0));
  sw_close(other);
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
  // Use an ungrabbed popup for the synthetic pointer serial. Real pointer
  // presses supply the compositor serial and grab before the first commit.
  assert(sw_menu_item(w, "Copy", 'c', 2));
  assert(sw_menu_item(w, "Toggle", 't', -1));
  w->x = w->w - 2;
  w->y = w->h - 2;
  button(w, NULL, 0, 0, 273, 1);
  assert(w->menu.surface);
  assert(wl_display_roundtrip(w->display) >= 0);
  assert(w->menu.ready && !w->menu.dirty);
  while (sw_poll(w, &ignored)) assert(!w->closed);
  menu_key(w, XKB_KEY_Down);
  menu_key(w, XKB_KEY_Return);
  assert(!w->menu.surface);
  assert(sw_poll(w, &ignored) == 3 && ignored.x == 'c' && ignored.y == 2);
  assert(menu_open(w, 0));
  menu_hover(w, 23, MENU_ROW + MENU_PAD);
  w->menu.inside = true;
  button(w, NULL, 0, 0, 272, 1);
  button(w, NULL, 0, 0, 272, 0);
  assert(sw_poll(w, &ignored) == 4 && !strcmp(ignored.text, "t"));
  assert(menu_open(w, 0));
  menu_key(w, XKB_KEY_Escape);
  assert(!w->menu.surface);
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
  // The standalone sanitizer executable owns all process font caches.
  pango_cairo_font_map_set_default(NULL);
  cairo_debug_reset_static_data();
  FcFini();
}
