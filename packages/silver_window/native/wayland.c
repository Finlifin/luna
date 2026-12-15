#define _GNU_SOURCE
#include "fractional-scale-v1.h"
#include "text-input-unstable-v3.h"
#include "viewporter.h"
#include "xdg-decoration-unstable-v1.h"
#include "xdg-shell.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include <wayland-cursor.h>
#include <xkbcommon/xkbcommon.h>

typedef struct {
  struct wl_buffer *buffer;
  uint32_t *pixels;
  int w, h;
  bool busy;
} Buffer;
typedef struct {
  int32_t kind, x, y, detail;
  char *text;
} Event;
typedef struct Window {
  struct wl_display *display;
  struct wl_registry *registry;
  struct wl_compositor *compositor;
  struct wl_shm *shm;
  struct wl_surface *surface, *cursor;
  struct wl_cursor_theme *theme;
  struct wl_callback *frame;
  struct xdg_wm_base *shell;
  struct xdg_surface *xdg;
  struct xdg_toplevel *top;
  struct zxdg_decoration_manager_v1 *decorations;
  struct zxdg_toplevel_decoration_v1 *deco;
  struct wp_viewporter *viewporter;
  struct wp_viewport *viewport;
  struct wp_fractional_scale_manager_v1 *scales;
  struct wp_fractional_scale_v1 *fractional;
  struct wl_seat *seat;
  struct wl_keyboard *keyboard;
  struct wl_pointer *pointer;
  struct wl_touch *touch;
  struct xkb_context *ctx;
  struct xkb_state *keys;
  struct zwp_text_input_manager_v3 *ime;
  struct zwp_text_input_v3 *input;
  struct wl_data_device_manager *manager;
  struct wl_data_device *device;
  struct wl_data_source *source;
  struct wl_data_offer *offer, *pending;
  char *copy, *paste, *commit;
  uint32_t serial;
  int w, h, next_w, next_h, scale, x, y, finger, repeat_ms, repeat_delay;
  uint32_t repeat_key;
  uint64_t repeat_at;
  bool ready, closed, composing;
  Buffer buffers[3];
  Event queue[256], last;
  unsigned head, count;
} Window;

uint64_t sw_now(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (uint64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
static int pixels(int logical, int scale) {
  return ((int64_t)logical * scale + 60) / 120;
}
int sw_width(Window *w) { return pixels(w->w, w->scale); }
int sw_height(Window *w) { return pixels(w->h, w->scale); }
int sw_scale(Window *w) { return w->scale; }
static void emit(Window *w, int kind, int a, int b, int c, const char *text) {
  unsigned i = (w->head + w->count) % 256;
  if (w->count && (kind == 6 || kind == 2) &&
      w->queue[(i + 255) % 256].kind == kind)
    i = (i + 255) % 256;
  else if (w->count == 256) {
    w->closed = true;
    return;
  } else
    w->count++;
  w->queue[i] = (Event){kind, a, b, c, text ? strdup(text) : NULL};
}
static void resize(Window *w) {
  if (sw_width(w) < 1 || sw_height(w) < 1 ||
      (int64_t)sw_width(w) * sw_height(w) > 33554432) {
    w->closed = true;
    return;
  }
  emit(w, 2, sw_width(w), sw_height(w), 0, NULL);
}
static void ping(void *d, struct xdg_wm_base *s, uint32_t serial) {
  xdg_wm_base_pong(s, serial);
}
static const struct xdg_wm_base_listener shell_listener = {ping};
static void configure(void *d, struct xdg_surface *s, uint32_t serial) {
  Window *w = d;
  xdg_surface_ack_configure(s, serial);
  w->ready = true;
  if (w->next_w > 0)
    w->w = w->next_w;
  if (w->next_h > 0)
    w->h = w->next_h;
  resize(w);
}
static const struct xdg_surface_listener configure_listener = {configure};
static void size_hint(void *d, struct xdg_toplevel *t, int32_t width,
                      int32_t height, struct wl_array *states) {
  Window *w = d;
  w->next_w = width;
  w->next_h = height;
}
static void close_window(void *d, struct xdg_toplevel *t) {
  ((Window *)d)->closed = true;
}
static const struct xdg_toplevel_listener top_listener = {
    .configure = size_hint, .close = close_window};
static void decoration(void *d, struct zxdg_toplevel_decoration_v1 *t,
                       uint32_t mode) {}
static const struct zxdg_toplevel_decoration_v1_listener deco_listener = {
    decoration};
static void preferred(void *d, struct wp_fractional_scale_v1 *f,
                      uint32_t scale) {
  Window *w = d;
  if (scale >= 30 && scale <= 960) {
    w->scale = scale;
    resize(w);
  }
}
static const struct wp_fractional_scale_v1_listener scale_listener = {
    preferred};
static void integer_scale(void *d, struct wl_surface *s, int32_t scale) {
  Window *w = d;
  if (!w->fractional && scale >= 1 && scale <= 8) {
    w->scale = scale * 120;
    resize(w);
  }
}
static void output(void *d, struct wl_surface *s, struct wl_output *o) {}
static void transform(void *d, struct wl_surface *s, uint32_t value) {}
static const struct wl_surface_listener surface_listener = {
    output, output, integer_scale, transform};
static void release(void *d, struct wl_buffer *b) {
  ((Buffer *)d)->busy = false;
}
static const struct wl_buffer_listener release_listener = {release};
static void frame_done(void *d, struct wl_callback *cb, uint32_t time) {
  Window *w = d;
  wl_callback_destroy(cb);
  w->frame = NULL;
}
static const struct wl_callback_listener frame_listener = {frame_done};
static void discard(Buffer *b) {
  if (b->buffer)
    wl_buffer_destroy(b->buffer);
  if (b->pixels)
    munmap(b->pixels, (size_t)b->w * b->h * 4);
  *b = (Buffer){0};
}
static bool allocate(Window *w, Buffer *b, int x, int y) {
  if (b->w == x && b->h == y)
    return true;
  discard(b);
  int fd = memfd_create("silver", MFD_CLOEXEC);
  if (fd < 0)
    return false;
  int n = x * y * 4;
  if (ftruncate(fd, n)) {
    close(fd);
    return false;
  }
  void *p = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (p == MAP_FAILED) {
    close(fd);
    return false;
  }
  struct wl_shm_pool *pool = wl_shm_create_pool(w->shm, fd, n);
  close(fd);
  if (!pool) {
    munmap(p, n);
    return false;
  }
  b->buffer =
      wl_shm_pool_create_buffer(pool, 0, x, y, x * 4, WL_SHM_FORMAT_XRGB8888);
  wl_shm_pool_destroy(pool);
  if (!b->buffer) {
    munmap(p, n);
    return false;
  }
  b->pixels = p;
  b->w = x;
  b->h = y;
  wl_buffer_add_listener(b->buffer, &release_listener, b);
  return true;
}
int sw_ready(Window *w) {
  if (!w->ready || w->closed || w->frame)
    return 0;
  for (int i = 0; i < 3; i++)
    if (!w->buffers[i].busy)
      return 1;
  return 0;
}
static Buffer *acquire(Window *w) {
  if (!sw_ready(w))
    return NULL;
  for (int i = 0; i < 3; i++) {
    Buffer *b = &w->buffers[i];
    if (b->busy)
      continue;
    if (allocate(w, b, sw_width(w), sw_height(w)))
      return b;
    w->closed = true;
    break;
  }
  return NULL;
}
static void submit(Window *w, Buffer *b) {
  if (!b || b->w != sw_width(w) || b->h != sw_height(w) || w->frame)
    return;
  if (w->viewport)
    wp_viewport_set_destination(w->viewport, w->w, w->h);
  else
    wl_surface_set_buffer_scale(w->surface, w->scale / 120);
  wl_surface_attach(w->surface, b->buffer, 0, 0);
  wl_surface_damage_buffer(w->surface, 0, 0, b->w, b->h);
  b->busy = true;
  w->frame = wl_surface_frame(w->surface);
  wl_callback_add_listener(w->frame, &frame_listener, w);
  wl_surface_commit(w->surface);
  wl_display_flush(w->display);
}
static uint32_t swap_rb(uint32_t c) {
  return (c & 0xff00) | ((c & 255) << 16) | ((c >> 16) & 255);
}
int sw_present(Window *w, const uint8_t *p, int width, int height, int native) {
  if (width != sw_width(w) || height != sw_height(w) || !p)
    return 0;
  Buffer *b = acquire(w);
  if (!b)
    return 0;
  if (native)
    memcpy(b->pixels, p, (size_t)width * height * 4);
  else
    for (int i = 0; i < width * height; i++) {
      uint32_t rgba;
      memcpy(&rgba, p + 4 * i, sizeof rgba);
      b->pixels[i] = swap_rb(rgba);
    }
  submit(w, b);
  return 1;
}
static void mouse(Window *w, int kind, int button) {
  emit(w, kind, pixels(w->x, w->scale), pixels(w->y, w->scale), button, NULL);
}
static void motion(void *d, struct wl_pointer *p, uint32_t time, wl_fixed_t x,
                   wl_fixed_t y) {
  Window *w = d;
  w->x = wl_fixed_to_int(x);
  w->y = wl_fixed_to_int(y);
  mouse(w, 6, 0);
}
static void enter(void *d, struct wl_pointer *p, uint32_t serial,
                  struct wl_surface *s, wl_fixed_t x, wl_fixed_t y) {
  Window *w = d;
  motion(d, p, 0, x, y);
  if (!w->theme)
    w->theme = wl_cursor_theme_load(NULL, 24, w->shm);
  struct wl_cursor *c =
      w->theme ? wl_cursor_theme_get_cursor(w->theme, "left_ptr") : NULL;
  if (c && c->image_count) {
    struct wl_cursor_image *i = c->images[0];
    struct wl_buffer *b = wl_cursor_image_get_buffer(i);
    if (!b)
      return;
    wl_pointer_set_cursor(p, serial, w->cursor, i->hotspot_x, i->hotspot_y);
    wl_surface_attach(w->cursor, b, 0, 0);
    wl_surface_damage(w->cursor, 0, 0, i->width, i->height);
    wl_surface_commit(w->cursor);
  }
}
static void leave(void *d, struct wl_pointer *p, uint32_t serial,
                  struct wl_surface *s) {
  emit(d, 6, -1, -1, 0, NULL);
}
static void button(void *d, struct wl_pointer *p, uint32_t serial,
                   uint32_t time, uint32_t code, uint32_t state) {
  Window *w = d;
  w->serial = serial;
  mouse(w, state ? 5 : 7, code == 272 ? 1 : code == 273 ? 3 : 2);
}
static void axis(void *d, struct wl_pointer *p, uint32_t time, uint32_t axis,
                 wl_fixed_t value) {
  if (!axis && value)
    emit(d, 8, value < 0 ? 1 : -1, 0, 0, NULL);
}
static const struct wl_pointer_listener pointer_listener = {.enter = enter,
                                                            .leave = leave,
                                                            .motion = motion,
                                                            .button = button,
                                                            .axis = axis};
static void touch_down(void *d, struct wl_touch *t, uint32_t serial,
                       uint32_t time, struct wl_surface *s, int32_t id,
                       wl_fixed_t x, wl_fixed_t y) {
  Window *w = d;
  if (w->finger != -1)
    return;
  w->serial = serial;
  w->finger = id;
  motion(d, NULL, time, x, y);
  mouse(w, 5, 1);
}
static void touch_move(void *d, struct wl_touch *t, uint32_t time, int32_t id,
                       wl_fixed_t x, wl_fixed_t y) {
  if (((Window *)d)->finger == id)
    motion(d, NULL, time, x, y);
}
static void touch_up(void *d, struct wl_touch *t, uint32_t serial,
                     uint32_t time, int32_t id) {
  Window *w = d;
  if (w->finger == id) {
    w->serial = serial;
    w->finger = -1;
    mouse(w, 7, 1);
    leave(d, NULL, 0, NULL);
  }
}
static void touch_cancel(void *d, struct wl_touch *t) {
  Window *w = d;
  w->finger = -1;
  emit(w, 7, -1, -1, 1, NULL);
}
static void touch_frame(void *d, struct wl_touch *t) {}
static const struct wl_touch_listener touch_listener = {.down = touch_down,
                                                        .up = touch_up,
                                                        .motion = touch_move,
                                                        .frame = touch_frame,
                                                        .cancel = touch_cancel};
static void keymap(void *d, struct wl_keyboard *k, uint32_t format, int fd,
                   uint32_t size) {
  Window *w = d;
  if (format == WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 && size) {
    char *m = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
    if (m != MAP_FAILED) {
      struct xkb_keymap *map = xkb_keymap_new_from_buffer(
          w->ctx, m, size - 1, XKB_KEYMAP_FORMAT_TEXT_V1, 0);
      if (map) {
        xkb_state_unref(w->keys);
        w->keys = xkb_state_new(map);
        xkb_keymap_unref(map);
      }
      munmap(m, size);
    }
  }
  close(fd);
}
static void focus(void *d, struct wl_keyboard *k, uint32_t serial,
                  struct wl_surface *s, struct wl_array *keys) {}
static void blur(void *d, struct wl_keyboard *k, uint32_t serial,
                 struct wl_surface *s) {
  Window *w = d;
  w->repeat_at = 0;
  emit(w, 9, 0, 0, 0, NULL);
}
static void mods(void *d, struct wl_keyboard *k, uint32_t serial,
                 uint32_t depressed, uint32_t latched, uint32_t locked,
                 uint32_t group) {
  Window *w = d;
  if (w->keys)
    xkb_state_update_mask(w->keys, depressed, latched, locked, 0, 0, group);
}
static void key_event(Window *w, uint32_t key) {
  struct xkb_state *s = w->keys;
  if (!s)
    return;
  uint32_t sym = xkb_state_key_get_one_sym(s, key);
  int mod = (xkb_state_mod_name_is_active(s, XKB_MOD_NAME_SHIFT,
                                          XKB_STATE_MODS_EFFECTIVE) > 0) |
            ((xkb_state_mod_name_is_active(s, XKB_MOD_NAME_CTRL,
                                           XKB_STATE_MODS_EFFECTIVE) > 0)
             << 1) |
            ((xkb_state_mod_name_is_active(s, XKB_MOD_NAME_ALT,
                                           XKB_STATE_MODS_EFFECTIVE) > 0)
             << 2);
  if (sym == XKB_KEY_KP_Enter)
    sym = XKB_KEY_Return;
  emit(w, 3, sym, mod, 0, NULL);
  char text[64];
  int n = xkb_state_key_get_utf8(s, key, text, sizeof text);
  if (n > 0 && n < 64 && (unsigned char)text[0] >= 32 && text[0] != 127 &&
      !(mod & 6) && !w->composing)
    emit(w, 4, 0, 0, 0, text);
}
static void key(void *d, struct wl_keyboard *k, uint32_t serial, uint32_t time,
                uint32_t code, uint32_t state) {
  Window *w = d;
  w->serial = serial;
  if (!state) {
    if (w->repeat_key == code + 8)
      w->repeat_at = 0;
    return;
  }
  key_event(w, code + 8);
  if (w->keys && w->repeat_ms &&
      xkb_keymap_key_repeats(xkb_state_get_keymap(w->keys), code + 8)) {
    w->repeat_key = code + 8;
    w->repeat_at = sw_now() + w->repeat_delay;
  }
}
static void repeat(void *d, struct wl_keyboard *k, int32_t rate,
                   int32_t delay) {
  Window *w = d;
  w->repeat_ms = rate > 0 ? 1000 / rate : 0;
  w->repeat_delay = delay;
}
static const struct wl_keyboard_listener keyboard_listener = {
    keymap, focus, blur, key, mods, repeat};
static void capabilities(void *d, struct wl_seat *s, uint32_t caps) {
  Window *w = d;
  if (caps & WL_SEAT_CAPABILITY_POINTER) {
    if (!w->pointer) {
      w->pointer = wl_seat_get_pointer(s);
      wl_pointer_add_listener(w->pointer, &pointer_listener, w);
    }
  } else if (w->pointer) {
    wl_pointer_release(w->pointer);
    w->pointer = NULL;
  }
  if (caps & WL_SEAT_CAPABILITY_KEYBOARD) {
    if (!w->keyboard) {
      w->keyboard = wl_seat_get_keyboard(s);
      wl_keyboard_add_listener(w->keyboard, &keyboard_listener, w);
    }
  } else if (w->keyboard) {
    wl_keyboard_release(w->keyboard);
    w->keyboard = NULL;
    w->repeat_at = 0;
  }
  if (caps & WL_SEAT_CAPABILITY_TOUCH) {
    if (!w->touch) {
      w->touch = wl_seat_get_touch(s);
      wl_touch_add_listener(w->touch, &touch_listener, w);
    }
  } else if (w->touch) {
    wl_touch_release(w->touch);
    w->touch = NULL;
  }
}
static void seat_name(void *d, struct wl_seat *s, const char *name) {}
static const struct wl_seat_listener seat_listener = {capabilities, seat_name};
static void ime_enter(void *d, struct zwp_text_input_v3 *i,
                      struct wl_surface *s) {
  zwp_text_input_v3_enable(i);
  zwp_text_input_v3_commit(i);
}
static void ime_leave(void *d, struct zwp_text_input_v3 *i,
                      struct wl_surface *s) {
  Window *w = d;
  w->composing = false;
  free(w->commit);
  w->commit = NULL;
}
static void preedit(void *d, struct zwp_text_input_v3 *i, const char *str,
                    int32_t a, int32_t b) {
  Window *w = d;
  w->composing = str && *str;
  emit(w, 10, a, b, 0, str ? str : "");
}
static void commit(void *d, struct zwp_text_input_v3 *i, const char *str) {
  Window *w = d;
  free(w->commit);
  w->commit = str ? strdup(str) : NULL;
}
static void delete_text(void *d, struct zwp_text_input_v3 *i, uint32_t a,
                        uint32_t b) {
  emit(d, 11, a, b, 0, NULL);
}
static void done(void *d, struct zwp_text_input_v3 *i, uint32_t serial) {
  Window *w = d;
  if (w->commit) {
    emit(w, 4, 0, 0, 0, w->commit);
    free(w->commit);
    w->commit = NULL;
  }
}
static const struct zwp_text_input_v3_listener input_listener = {
    .enter = ime_enter,
    .leave = ime_leave,
    .preedit_string = preedit,
    .commit_string = commit,
    .delete_surrounding_text = delete_text,
    .done = done};
static const char mime[] = "text/plain;charset=utf-8";
static void target(void *d, struct wl_data_source *s, const char *type) {}
static void send_copy(void *d, struct wl_data_source *s, const char *type,
                      int fd) {
  Window *w = d;
  if (w->copy && w->source == s) {
    size_t n = strlen(w->copy);
    if (n <= 4096 && fcntl(fd, F_SETFL, O_NONBLOCK) >= 0) {
      ssize_t written = write(fd, w->copy, n);
      (void)written;
    }
  }
  close(fd);
}
static void cancelled(void *d, struct wl_data_source *s) {
  Window *w = d;
  if (w->source == s)
    w->source = NULL;
  wl_data_source_destroy(s);
}
static const struct wl_data_source_listener source_listener = {
    .target = target, .send = send_copy, .cancelled = cancelled};
static void offered(void *d, struct wl_data_offer *o, const char *type) {}
static const struct wl_data_offer_listener offer_listener = {.offer = offered};
static void new_offer(void *d, struct wl_data_device *dev,
                      struct wl_data_offer *o) {
  Window *w = d;
  if (w->pending)
    wl_data_offer_destroy(w->pending);
  w->pending = o;
  wl_data_offer_add_listener(o, &offer_listener, w);
}
static void selection(void *d, struct wl_data_device *dev,
                      struct wl_data_offer *o) {
  Window *w = d;
  if (w->offer)
    wl_data_offer_destroy(w->offer);
  w->offer = o;
  if (o == w->pending)
    w->pending = NULL;
}
static void drag_enter(void *d, struct wl_data_device *dev, uint32_t serial,
                       struct wl_surface *s, wl_fixed_t x, wl_fixed_t y,
                       struct wl_data_offer *o) {
  if (o)
    wl_data_offer_accept(o, serial, NULL);
}
static void drag_end(void *d, struct wl_data_device *dev) {}
static void drag_motion(void *d, struct wl_data_device *dev, uint32_t time,
                        wl_fixed_t x, wl_fixed_t y) {}
static const struct wl_data_device_listener device_listener = {
    new_offer, drag_enter, drag_end, drag_motion, drag_end, selection};
int sw_copy(Window *w, const char *str) {
  if (!w->device || !w->serial || strlen(str) > 4096)
    return 0;
  if (w->source)
    wl_data_source_destroy(w->source);
  free(w->copy);
  w->copy = strdup(str);
  w->source = wl_data_device_manager_create_data_source(w->manager);
  wl_data_source_add_listener(w->source, &source_listener, w);
  wl_data_source_offer(w->source, mime);
  wl_data_source_offer(w->source, "text/plain");
  wl_data_device_set_selection(w->device, w->source, w->serial);
  wl_display_flush(w->display);
  return 1;
}
const char *sw_paste(Window *w) {
  if (w->source)
    return w->copy;
  if (!w->offer)
    return NULL;
  int f[2];
  if (pipe2(f, O_CLOEXEC))
    return NULL;
  wl_data_offer_receive(w->offer, mime, f[1]);
  close(f[1]);
  wl_display_flush(w->display);
  free(w->paste);
  w->paste = calloc(65536, 1);
  struct pollfd p = {f[0], POLLIN, 0};
  size_t off = 0;
  while (w->paste && off < 65535 && poll(&p, 1, 100) > 0) {
    ssize_t n = read(f[0], w->paste + off, 65535 - off);
    if (n <= 0)
      break;
    off += n;
  }
  close(f[0]);
  return w->paste;
}
static void global(void *d, struct wl_registry *r, uint32_t name,
                   const char *type, uint32_t v) {
  Window *w = d;
#define BIND(field, iface, min, max)                                           \
  if (!w->field && v >= min && !strcmp(type, #iface)) {                        \
    w->field =                                                                 \
        wl_registry_bind(r, name, &iface##_interface, v > max ? max : v);      \
    return;                                                                    \
  }
  BIND(compositor, wl_compositor, 4, 6)
  BIND(shm, wl_shm, 1, 1)
  BIND(seat, wl_seat, 4, 4)
  BIND(shell, xdg_wm_base, 1, 1)
  BIND(decorations, zxdg_decoration_manager_v1, 1, 1)
  BIND(viewporter, wp_viewporter, 1, 1)
  BIND(scales, wp_fractional_scale_manager_v1, 1, 1)
  BIND(manager, wl_data_device_manager, 1, 1)
  BIND(ime, zwp_text_input_manager_v3, 1, 1)
}
static void removed(void *d, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener registry_listener = {global, removed};
void sw_close(Window *w) {
  if (!w)
    return;
  for (unsigned i = 0; i < w->count; i++)
    free(w->queue[(w->head + i) % 256].text);
  free(w->last.text);
  free(w->paste);
  free(w->copy);
  free(w->commit);
  for (int i = 0; i < 3; i++)
    discard(&w->buffers[i]);
  if (w->theme)
    wl_cursor_theme_destroy(w->theme);
  xkb_state_unref(w->keys);
  xkb_context_unref(w->ctx);
#define DROP(field, iface)                                                     \
  if (w->field)                                                                \
  iface##_destroy(w->field)
  DROP(frame, wl_callback);
  DROP(input, zwp_text_input_v3);
  DROP(ime, zwp_text_input_manager_v3);
  DROP(offer, wl_data_offer);
  DROP(pending, wl_data_offer);
  DROP(source, wl_data_source);
  DROP(device, wl_data_device);
  DROP(manager, wl_data_device_manager);
  DROP(touch, wl_touch);
  DROP(keyboard, wl_keyboard);
  DROP(pointer, wl_pointer);
  DROP(seat, wl_seat);
  DROP(deco, zxdg_toplevel_decoration_v1);
  DROP(decorations, zxdg_decoration_manager_v1);
  DROP(fractional, wp_fractional_scale_v1);
  DROP(scales, wp_fractional_scale_manager_v1);
  DROP(viewport, wp_viewport);
  DROP(viewporter, wp_viewporter);
  DROP(top, xdg_toplevel);
  DROP(xdg, xdg_surface);
  DROP(shell, xdg_wm_base);
  DROP(cursor, wl_surface);
  DROP(surface, wl_surface);
  DROP(shm, wl_shm);
  DROP(compositor, wl_compositor);
  DROP(registry, wl_registry);
  if (w->display)
    wl_display_disconnect(w->display);
  free(w);
}
void sw_title(Window *w, const char *title) {
  xdg_toplevel_set_title(w->top, title);
}
Window *sw_open(const char *title, int width, int height) {
  Window *w = calloc(1, sizeof *w);
  if (!w)
    return NULL;
  w->display = wl_display_connect(NULL);
  w->ctx = xkb_context_new(0);
  w->w = width;
  w->h = height;
  w->scale = 120;
  w->finger = -1;
  if (!w->display || !w->ctx)
    goto fail;
  w->registry = wl_display_get_registry(w->display);
  wl_registry_add_listener(w->registry, &registry_listener, w);
  if (wl_display_roundtrip(w->display) < 0 || !w->compositor || !w->shell ||
      !w->shm)
    goto fail;
  xdg_wm_base_add_listener(w->shell, &shell_listener, w);
  w->surface = wl_compositor_create_surface(w->compositor);
  w->cursor = wl_compositor_create_surface(w->compositor);
  wl_surface_add_listener(w->surface, &surface_listener, w);
  w->xdg = xdg_wm_base_get_xdg_surface(w->shell, w->surface);
  xdg_surface_add_listener(w->xdg, &configure_listener, w);
  w->top = xdg_surface_get_toplevel(w->xdg);
  xdg_toplevel_add_listener(w->top, &top_listener, w);
  sw_title(w, title);
  xdg_toplevel_set_app_id(w->top, "org.flurry.silver");
  if (w->decorations) {
    w->deco = zxdg_decoration_manager_v1_get_toplevel_decoration(w->decorations,
                                                                 w->top);
    zxdg_toplevel_decoration_v1_add_listener(w->deco, &deco_listener, w);
    zxdg_toplevel_decoration_v1_set_mode(
        w->deco, ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
  }
  if (w->scales && w->viewporter) {
    w->viewport = wp_viewporter_get_viewport(w->viewporter, w->surface);
    w->fractional = wp_fractional_scale_manager_v1_get_fractional_scale(
        w->scales, w->surface);
    wp_fractional_scale_v1_add_listener(w->fractional, &scale_listener, w);
  }
  if (w->seat) {
    wl_seat_add_listener(w->seat, &seat_listener, w);
    if (w->manager) {
      w->device = wl_data_device_manager_get_data_device(w->manager, w->seat);
      wl_data_device_add_listener(w->device, &device_listener, w);
    }
    if (w->ime) {
      w->input = zwp_text_input_manager_v3_get_text_input(w->ime, w->seat);
      zwp_text_input_v3_add_listener(w->input, &input_listener, w);
    }
  }
  wl_surface_commit(w->surface);
  while (!w->ready)
    if (wl_display_dispatch(w->display) < 0)
      goto fail;
  if (!w->closed)
    return w;
fail:
  sw_close(w);
  return NULL;
}
void sw_wait(Window *w, int ms) {
  if (w->count || w->closed)
    return;
  if (w->repeat_at) {
    int64_t left = (int64_t)w->repeat_at - (int64_t)sw_now();
    if (left <= 0) {
      key_event(w, w->repeat_key);
      w->repeat_at = sw_now() + w->repeat_ms;
      return;
    }
    if (ms < 0 || ms > left)
      ms = left;
  }
  struct pollfd p = {wl_display_get_fd(w->display), POLLIN, 0};
  if (wl_display_dispatch_pending(w->display) < 0) {
    w->closed = true;
    return;
  }
  if (wl_display_flush(w->display) < 0 && errno == EAGAIN)
    p.events |= POLLOUT;
  if (!w->count && poll(&p, 1, ms) > 0 &&
      (p.revents & (POLLIN | POLLERR | POLLHUP)) &&
      wl_display_dispatch(w->display) < 0)
    w->closed = true;
}
int sw_poll(Window *w, Event *out) {
  sw_wait(w, 0);
  if (w->closed)
    return 1;
  if (!w->count)
    return 0;
  free(w->last.text);
  *out = w->last = w->queue[w->head];
  w->head = (w->head + 1) % 256;
  w->count--;
  return out->kind;
}
