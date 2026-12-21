// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include "cursor-shape-v1.h"
#include "fractional-scale-v1.h"
#include "presentation-time.h"
#include "text-input-unstable-v3.h"
#include "viewporter.h"
#include "xdg-decoration-unstable-v1.h"
#include "xdg-shell.h"
#include "xdg-foreign-unstable-v2.h"
#include "xdg-dialog-v1.h"
#include <libportal/portal.h>
#include <glib.h>
#include <pango/pangocairo.h>
#include <pthread.h>
#include <signal.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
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
  bool busy, xbgr;
} Buffer;
typedef struct {
  int32_t kind, x, y, detail;
  char *text;
} Event;
#include "../../silver_draw/native/vulkan.h"

#include "../../silver_draw/native/dma_feed.h"

typedef struct PresentationClock {
  struct wp_presentation_feedback *feedback[4];
  _Atomic uint64_t presented_ns, refresh_ns;
  bool trace;
} PresentationClock;

#include "decoration.h"

enum { TRANSFERS = 10 };
typedef struct {
  int fd, event;
  size_t used, capacity;
  char *data;
} Transfer;

typedef struct {
  char *label;
  int sym, mods;
} MenuItem;
typedef struct {
  MenuItem items[24];
  int count, hover, height;
  struct wl_surface *surface;
  struct xdg_surface *xdg;
  struct xdg_popup *role;
  struct wp_viewport *view;
  Buffer buffers[3];
  bool ready, dirty, inside;
} Popup;

typedef struct Window {
  Popup menu;
  uint32_t menu_release;
  struct Picker *picker;
  struct zxdg_exporter_v2 *exporter;
  struct zxdg_importer_v2 *importer;
  struct zxdg_exported_v2 *exported;
  struct zxdg_imported_v2 *imported;
  struct xdg_wm_dialog_v1 *dialogs;
  struct xdg_dialog_v1 *dialog;
  char *export_handle;
  struct Access *accessibility;
  GHashTable *accessible_nodes;
  Transfer transfers[TRANSFERS];
  int paste_token;
  const char *pending_text, *text_type;
  struct wl_data_offer *drag, *receiving;
  struct wl_data_source *drag_source;
  char *drag_payload;
  const char *drag_type;
  uint32_t drag_serial;
  int drop_x, drop_y;
  bool accept_text;
  bool accept_files, pending_files;
  Caption caption;
  PresentationClock clock;
  SilverDmaFeed *feed;
  bool feed_ready;
  Gpu *gpu;
  struct wp_presentation *timing;
  bool monotonic;
  uint64_t wait_deadline, motion_ns;
  uint32_t motion_ms;
  int wake_fd;
  struct wl_display *display;
  struct wl_registry *registry;
  struct wl_compositor *compositor;
  struct wl_shm *shm;
  struct wl_surface *surface, *cursor;
  struct wl_cursor_theme *theme;
  struct wp_cursor_shape_manager_v1 *shapes;
  struct wp_cursor_shape_device_v1 *shape;
  struct wp_viewport *cursor_view;
  uint32_t enter_serial;
  int theme_size;
  bool pointer_inside;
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
  char *copy, *paste, *commit, *preedit;
  int preedit_start, preedit_end;
  int ime_x, ime_y, ime_h;
  bool ime_inside;
  uint32_t serial;
  int w, h, next_w, next_h, scale, x, y, finger, repeat_ms, repeat_delay;
  uint32_t repeat_key;
  uint64_t repeat_at;
  bool supports_xbgr;
  bool ready, closed, failure_reported, composing;
  Buffer buffers[3];
  Event queue[256], last;
  unsigned head, count;
} Window;

uint64_t sw_now_ns(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}
uint64_t sw_last_present(Window *w) {
  return atomic_load(&w->clock.presented_ns);
}
uint64_t sw_refresh(Window *w) {
  return atomic_load(&w->clock.refresh_ns);
}
uint64_t sw_motion_ns(Window *w) { return w->motion_ns; }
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
  if (w->count && ((kind == 6 && w->count >= 192) || kind == 2) &&
      w->queue[(i + 255) % 256].kind == kind)
    i = (i + 255) % 256;
  else if (w->count == 256) {
    w->closed = true;
    return;
  } else
    w->count++;
  w->queue[i] = (Event){kind, a, b, c, text ? strdup(text) : NULL};
}
static void gpu_configure(Window *w) {
  if (w->viewport)
    wp_viewport_set_destination(w->viewport, w->w, w->h);
  else
    wl_surface_set_buffer_scale(w->surface, w->scale / 120);
}
static void resize(Window *w) {
  if (w->caption.height) w->caption.dirty = true;
  if (sw_width(w) < 1 || sw_height(w) < 1 ||
      (int64_t)sw_width(w) * sw_height(w) > 33554432) {
    w->closed = true;
    return;
  }
  if (w->gpu)
    gpu_configure(w);
  emit(w, 2, sw_width(w), sw_height(w), 0, NULL);
}
static void ping(void *d, struct xdg_wm_base *s, uint32_t serial) {
  xdg_wm_base_pong(s, serial);
}
static const struct xdg_wm_base_listener shell_listener = {ping};
static void caption_configure(Window *w);
static void configure(void *d, struct xdg_surface *s, uint32_t serial) {
  Window *w = d;
  xdg_surface_ack_configure(s, serial);
  w->ready = true;
  caption_configure(w);
  resize(w);
}
static const struct xdg_surface_listener configure_listener = {configure};
static void size_hint(void *d, struct xdg_toplevel *t, int32_t width,
                      int32_t height, struct wl_array *states) {
  Window *w = d;
  w->next_w = width;
  w->next_h = height;
  Caption *c = &w->caption;
  c->next_maximized = c->next_activated = c->next_fullscreen = false;
  uint32_t *item;
  wl_array_for_each(item, states) {
    if (*item == XDG_TOPLEVEL_STATE_ACTIVATED) c->next_activated = true;
    if (*item == XDG_TOPLEVEL_STATE_MAXIMIZED) c->next_maximized = true;
    if (*item == XDG_TOPLEVEL_STATE_FULLSCREEN) c->next_fullscreen = true;
  }
}
static void close_window(void *d, struct xdg_toplevel *t) {
  // A toplevel close is a request. The client may keep drawing to confirm.
  emit(d, 1, 0, 0, 0, NULL);
}
static const struct xdg_toplevel_listener top_listener = {
    .configure = size_hint, .close = close_window};
static void decoration(void *d, struct zxdg_toplevel_decoration_v1 *t,
                       uint32_t mode) {
  Window *w = d;
  w->caption.client = mode == ZXDG_TOPLEVEL_DECORATION_V1_MODE_CLIENT_SIDE;
}
static const struct zxdg_toplevel_decoration_v1_listener deco_listener = {
    decoration};
static void apply_cursor(Window *w);
static void preferred(void *d, struct wp_fractional_scale_v1 *f,
                      uint32_t scale) {
  Window *w = d;
  if (scale >= 30 && scale <= 960) {
    w->scale = scale;
    apply_cursor(w);
    resize(w);
  }
}
static const struct wp_fractional_scale_v1_listener scale_listener = {
    preferred};
static void integer_scale(void *d, struct wl_surface *s, int32_t scale) {
  Window *w = d;
  if (!w->fractional && scale >= 1 && scale <= 8) {
    w->scale = scale * 120;
    apply_cursor(w);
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
static bool allocate(Window *w, Buffer *b, int x, int y, bool xbgr) {
  if (b->w == x && b->h == y && b->xbgr == xbgr)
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
  b->buffer = wl_shm_pool_create_buffer(pool, 0, x, y, x * 4,
                                        xbgr ? WL_SHM_FORMAT_XBGR8888
                                             : WL_SHM_FORMAT_XRGB8888);
  wl_shm_pool_destroy(pool);
  if (!b->buffer) {
    munmap(p, n);
    return false;
  }
  b->xbgr = xbgr;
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
static Buffer *acquire(Window *w, bool xbgr) {
  if (!sw_ready(w))
    return NULL;
  for (int i = 0; i < 3; i++) {
    Buffer *b = &w->buffers[i];
    if (b->busy)
      continue;
    if (allocate(w, b, sw_width(w), sw_height(w), xbgr))
      return b;
    w->closed = true;
    break;
  }
  return NULL;
}
static void feedback_output(void *data, struct wp_presentation_feedback *f,
                            struct wl_output *o) {}
static void release_feedback(void *data, struct wp_presentation_feedback *f) {
  PresentationClock *clock = data;
  for (int i = 0; i < 4; i++)
    if (clock->feedback[i] == f)
      clock->feedback[i] = NULL;
  wp_presentation_feedback_destroy(f);
}
static void presented(void *data, struct wp_presentation_feedback *f,
                      uint32_t hi, uint32_t lo, uint32_t ns, uint32_t refresh,
                      uint32_t seq_hi, uint32_t seq_lo, uint32_t flags) {
  PresentationClock *clock = data;
  uint64_t stamp = (((uint64_t)hi << 32) | lo) * 1000000000ull + ns;
  if (stamp > atomic_load(&clock->presented_ns)) {
    atomic_store(&clock->refresh_ns, refresh);
    atomic_store(&clock->presented_ns, stamp);
  }
  if (clock->trace)
    fprintf(stderr, "silver presented %llu\n", (unsigned long long)stamp);
  release_feedback(clock, f);
}
static const struct wp_presentation_feedback_listener feedback_listener = {
    feedback_output, presented, release_feedback};
static void observe_frame(PresentationClock *clock, struct wp_presentation *timing,
                          struct wl_surface *surface) {
  if (!timing)
    return;
  for (int i = 0; i < 4; i++) {
    if (clock->feedback[i])
      continue;
    struct wp_presentation_feedback *f = wp_presentation_feedback(timing, surface);
    if (f) {
      clock->feedback[i] = f;
      wp_presentation_feedback_add_listener(f, &feedback_listener, clock);
    }
    return;
  }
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
  if (w->monotonic)
    observe_frame(&w->clock, w->timing, w->surface);
  wl_surface_commit(w->surface);
  wl_display_flush(w->display);
}
int sw_gpu_active(Window *w) { return w->gpu && !w->gpu->web; }
static Gpu *attach_queue(Window *w, Gpu *g);
Gpu *sw_webgpu_open(Window *w) {
  if (w->gpu)
    return w->gpu->web ? w->gpu : NULL;
  Gpu *g = calloc(1, sizeof *g);
  if (!g)
    return NULL;
  Dl_info owner;
  char *path = NULL;
  if (dladdr((void *)sw_webgpu_open, &owner) && owner.dli_fname) {
    const char *end = strrchr(owner.dli_fname, '/');
    if (end && asprintf(&path, "%.*s/libsilver_webgpu.so",
                        (int)(end - owner.dli_fname), owner.dli_fname) >= 0) {
      g->module = dlopen(path, RTLD_NOW | RTLD_LOCAL);
      free(path);
    }
  }
  if (!g->module)
    g->module = dlopen("libsilver_webgpu.so", RTLD_NOW | RTLD_LOCAL);
  if (g->module)
    g->api = dlsym(g->module, "silver_webgpu_v2");
  if (!g->api) {
    fprintf(stderr, "Silver WebGPU module unavailable: %s\n", dlerror());
    gpu_drop(g);
    return NULL;
  }
  g->web = g->api->open(w->display, w->surface);
  if (!g->web) {
    gpu_drop(g);
    return NULL;
  }
  return attach_queue(w, g);
}
Gpu *sw_gpu_open(Window *w) {
  if (w->gpu)
    return w->gpu->web ? NULL : w->gpu;
  Gpu *g = calloc(1, sizeof *g);
  if (!g || !gpu_init(g, w->display, w->surface)) {
    gpu_drop(g);
    return NULL;
  }
  VkPhysicalDeviceProperties props;
  vkGetPhysicalDeviceProperties(g->physical, &props);
  fprintf(stderr, "Silver Vulkan 1.3 / %s\n", props.deviceName);
  return attach_queue(w, g);
}
static Gpu *attach_queue(Window *w, Gpu *g) {
  g->clock = &w->clock;
  g->display = w->display;
  g->interrupt_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  g->events = wl_display_create_queue(w->display);
  g->wrapped = wl_proxy_create_wrapper(w->surface);
  if (g->interrupt_fd < 0 || !g->events || !g->wrapped) {
    if (g->interrupt_fd >= 0)
      close(g->interrupt_fd);
    if (g->wrapped)
      wl_proxy_wrapper_destroy(g->wrapped);
    if (g->events)
      wl_event_queue_destroy(g->events);
    gpu_drop(g);
    return NULL;
  }
  wl_proxy_set_queue((struct wl_proxy *)g->wrapped, g->events);
  if (w->timing && w->monotonic) {
    g->timing = wl_proxy_create_wrapper(w->timing);
    if (g->timing)
      wl_proxy_set_queue((struct wl_proxy *)g->timing, g->events);
  }
  gpu_configure(w);
  w->gpu = g;
  return g;
}

// Only the compositor dispatches this queue. The original wl_surface and
// its input/configure listeners remain on the UI queue.
static void tick_done(void *data, struct wl_callback *cb, uint32_t time) {
  Gpu *g = data;
  wl_callback_destroy(cb);
  g->tick = NULL;
}
static const struct wl_callback_listener tick_listener = {tick_done};

void sw_gpu_interrupt(Gpu *g) {
  if (!g)
    return;
  uint64_t n = 1;
  while (write(g->interrupt_fd, &n, sizeof n) < 0 && errno == EINTR) {
  }
}

int sw_gpu_wait(Gpu *g) {
  while (g->tick) {
    if (wl_display_prepare_read_queue(g->display, g->events) < 0) {
      if (wl_display_dispatch_queue_pending(g->display, g->events) < 0)
        return 0;
      continue;
    }
    struct pollfd fds[2] = {{wl_display_get_fd(g->display), POLLIN, 0},
                            {g->interrupt_fd, POLLIN, 0}};
    if (wl_display_flush(g->display) < 0) {
      if (errno != EAGAIN) {
        wl_display_cancel_read(g->display);
        return 0;
      }
      fds[0].events |= POLLOUT;
    }
    int rc = poll(fds, 2, -1);
    if (rc < 0 || fds[1].revents || !(fds[0].revents & POLLIN)) {
      wl_display_cancel_read(g->display);
      if ((rc < 0 && errno != EINTR) || fds[1].revents ||
          (fds[0].revents & (POLLHUP | POLLERR | POLLNVAL)))
        return 0;
      continue;
    }
    if (wl_display_read_events(g->display) < 0)
      return 0;
  }
  return 1;
}

int sw_gpu_present(Gpu *g) {
  if (!g || !g->pending || g->tick)
    return 0;
  g->tick = wl_surface_frame(g->wrapped);
  if (!g->tick)
    return 0;
  wl_callback_add_listener(g->tick, &tick_listener, g);
  observe_frame(g->clock, g->timing, g->wrapped);
  if (!gpu_present(g))
    return 0;
  if (g->rebuild) {
    wl_callback_destroy(g->tick);
    g->tick = NULL;
  }
  return wl_display_flush(g->display) >= 0 || errno == EAGAIN;
}
void sw_maximize(Window *w) {
  xdg_toplevel_set_maximized(w->top);
  wl_surface_commit(w->surface);
  wl_display_roundtrip(w->display);
}

int sw_viewport_open(Window *w) {
  if (w->gpu || w->frame)
    return 0;
  Gpu *g = sw_gpu_open(w);
  return g && viewport_init(g);
}

// UI-thread path. FIFO image acquisition provides back pressure. Request
// feedback on the default queue so input and timing share one event pump.
int sw_viewport(Window *w, const ViewportFrame *v, uint32_t width,
                uint32_t height, int measure) {
  Gpu *g = w->gpu;
  if (w->frame || !g || !g->viewport[4] || !v || width != (uint32_t)sw_width(w) ||
      height != (uint32_t)sw_height(w))
    return 0;
  GpuFrame frame = {.width = width, .height = height};
  uint64_t start = measure ? sw_now_ns() : 0;
  if (!draw_frame(g, &frame, v))
    return 0;
  if (measure && vkWaitForFences(g->device, 1, &g->flights[g->slot].fence,
                                 VK_TRUE, 2000000000ull) != VK_SUCCESS)
    return 0;
  if (measure)
    fprintf(stderr, "viewport fence %llu acquire %llu\n",
            (unsigned long long)(sw_now_ns() - start - g->acquire_ns),
            (unsigned long long)g->acquire_ns);
  w->frame = wl_surface_frame(w->surface);
  if (!w->frame)
    return 0;
  wl_callback_add_listener(w->frame, &frame_listener, w);
  if (w->monotonic)
    observe_frame(&w->clock, w->timing, w->surface);
  return gpu_present(g) && (wl_display_flush(w->display) >= 0 || errno == EAGAIN);
}

static uint32_t swap_rb(uint32_t c) {
  return (c & 0xff00) | ((c & 255) << 16) | ((c >> 16) & 255);
}
#include "caption.h"
#include "popup.h"

int sw_present(Window *w, const uint8_t *p, int width, int height, int native) {
  if (width != sw_width(w) || height != sw_height(w) || !p)
    return 0;
  Buffer *b = acquire(w, !native && w->supports_xbgr);
  if (!b)
    return 0;
  if (native || b->xbgr)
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
  if (p && w->menu.surface) {
    if (w->menu.inside)
      menu_hover(w, wl_fixed_to_int(x), wl_fixed_to_int(y));
    return;
  }
  w->x = wl_fixed_to_int(x);
  w->y = wl_fixed_to_int(y);
  bool title = p ? w->caption.inside : w->caption.touching;
  caption_motion(w, title, w->x, w->y);
  if (!title) mouse(w, 6, (int32_t)time);
}
static int cursor_size(const char *value) {
  if (!value || !*value)
    return 24;
  char *end;
  long size = strtol(value, &end, 10);
  return !*end && size > 0 && size <= 512 ? (int)size : 24;
}

static struct wl_cursor_image *cursor_image(Window *w, const char *name,
                                            int size) {
  if (!w->theme || w->theme_size != size) {
    struct wl_cursor_theme *next = wl_cursor_theme_load(name, size, w->shm);
    if (!next)
      return NULL;
    if (w->theme)
      wl_cursor_theme_destroy(w->theme);
    w->theme = next;
    w->theme_size = size;
  }
  struct wl_cursor *c = wl_cursor_theme_get_cursor(w->theme, "default");
  if (!c)
    c = wl_cursor_theme_get_cursor(w->theme, "left_ptr");
  return c && c->image_count ? c->images[0] : NULL;
}

static void apply_cursor(Window *w) {
  if (!w->pointer || !w->pointer_inside)
    return;
  if (w->caption.edge && w->shape) {
    wp_cursor_shape_device_v1_set_shape(w->shape, w->enter_serial,
                                       edge_cursor(w->caption.edge));
    return;
  }
  const char *theme = getenv("XCURSOR_THEME");
  const char *size = getenv("XCURSOR_SIZE");
  // A compositor-managed cursor tracks desktop preference changes.
  if (w->shape && (!theme || !*theme) && (!size || !*size)) {
    wp_cursor_shape_device_v1_set_shape(w->shape, w->enter_serial,
                                        WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT);
    return;
  }
  int logical = cursor_size(size);
  int physical = pixels(logical, w->scale);
  struct wl_cursor_image *i = cursor_image(
      w, theme && *theme ? theme : NULL, physical > 0 ? physical : 1);
  struct wl_buffer *b = i ? wl_cursor_image_get_buffer(i) : NULL;
  if (!b || !i->width || !i->height) {
    if (w->shape)
      wp_cursor_shape_device_v1_set_shape(w->shape, w->enter_serial,
                                          WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT);
    return;
  }
  // Cursor hotspots use surface coordinates. Scale the selected theme
  // image and hotspot together, including non-integer output scales.
  int width = i->width, height = i->height;
  if (w->cursor_view) {
    // Theme files provide discrete sizes. Keep the logical cursor size
    // stable when the closest available bitmap changes between outputs.
    uint32_t extent = i->width > i->height ? i->width : i->height;
    width = (i->width * logical + extent / 2) / extent;
    height = (i->height * logical + extent / 2) / extent;
    if (!width) width = 1;
    if (!height) height = 1;
    wp_viewport_set_destination(w->cursor_view, width, height);
  } else {
    int scale = w->scale / 120;
    if (scale < 1 || i->width % scale || i->height % scale)
      scale = 1;
    wl_surface_set_buffer_scale(w->cursor, scale);
    width /= scale;
    height /= scale;
  }
  int hx = (i->hotspot_x * width + i->width / 2) / i->width;
  int hy = (i->hotspot_y * height + i->height / 2) / i->height;
  wl_pointer_set_cursor(w->pointer, w->enter_serial, w->cursor, hx, hy);
  wl_surface_attach(w->cursor, b, 0, 0);
  wl_surface_damage_buffer(w->cursor, 0, 0, i->width, i->height);
  wl_surface_commit(w->cursor);
}

static void enter(void *d, struct wl_pointer *p, uint32_t serial,
                  struct wl_surface *s, wl_fixed_t x, wl_fixed_t y) {
  Window *w = d;
  w->menu.inside = s == w->menu.surface;
  w->caption.inside = s == w->caption.surface;
  w->pointer_inside = true;
  w->enter_serial = serial;
  motion(d, p, 0, x, y);
  apply_cursor(w);
}
static void leave(void *d, struct wl_pointer *p, uint32_t serial,
                  struct wl_surface *s) {
  Window *w = d;
  w->pointer_inside = false;
  w->drag_serial = 0;
  w->caption.edge = 0;
  if (w->menu.inside) {
    w->menu.inside = false;
    menu_hover(w, -1, -1);
    return;
  }
  if (w->caption.inside) {
    w->caption.inside = false;
    w->caption.down = w->caption.over = 0;
    w->caption.dirty = true;
    return;
  }
  emit(d, 6, -1, -1, 0, NULL);
}
static int key_modifiers(struct xkb_state *s) {
  if (!s) return 0;
  int mod = (xkb_state_mod_name_is_active(s, XKB_MOD_NAME_SHIFT,
                                          XKB_STATE_MODS_EFFECTIVE) > 0) |
            ((xkb_state_mod_name_is_active(s, XKB_MOD_NAME_CTRL,
                                           XKB_STATE_MODS_EFFECTIVE) > 0)
             << 1) |
            ((xkb_state_mod_name_is_active(s, XKB_MOD_NAME_ALT,
                                           XKB_STATE_MODS_EFFECTIVE) > 0)
             << 2);
  return mod;
}
static void button(void *d, struct wl_pointer *p, uint32_t serial,
                   uint32_t time, uint32_t code, uint32_t state) {
  Window *w = d;
  w->serial = serial;
  if (w->clock.trace)
    fprintf(stderr, "silver %s %llu\n", state ? "press" : "release",
            (unsigned long long)sw_now_ns());
  if (w->menu.surface) {
    if (state) menu_activate(w, w->menu.inside && code == 272 ? w->menu.hover : -1);
    w->menu_release = state ? code : 0;
    return;
  }
  if (!state && w->menu_release == code) {
    w->menu_release = 0;
    return;
  }
  if (state) w->menu_release = 0;
  if (state && code == 273 && !w->caption.inside && !key_modifiers(w->keys) &&
      menu_open(w, serial))
    return;
  if (caption_button(w, w->caption.inside, serial, time, code, state)) return;
  if (code == 272) w->drag_serial = state ? serial : 0;
  int id = code == 272 ? 1 : code == 273 ? 3 : 2;
  mouse(w, state ? 5 : 7, id | (key_modifiers(w->keys) << 8));
}
static void axis(void *d, struct wl_pointer *p, uint32_t time, uint32_t axis,
                 wl_fixed_t value) {
  if (!((Window *)d)->menu.surface && !axis && value && !((Window *)d)->caption.inside)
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
  w->caption.touching = s == w->caption.surface;
  motion(d, NULL, time, x, y);
  if (caption_button(w, w->caption.touching, serial, time, 272, true)) {
    w->caption.touching = true;
    return;
  }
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
    if (w->caption.touching) {
      caption_button(w, true, serial, time, 272, false);
      w->caption.touching = false;
      w->caption.over = 0;
      return;
    }
    mouse(w, 7, 1);
    leave(d, NULL, 0, NULL);
  }
}
static void touch_cancel(void *d, struct wl_touch *t) {
  Window *w = d;
  w->finger = -1;
  if (w->caption.touching) {
    w->caption.touching = false;
    w->caption.down = w->caption.over = 0;
    w->caption.dirty = true;
    return;
  }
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
  if (!w->menu.surface) emit(w, 9, 0, 0, 0, NULL);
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
  int mod = key_modifiers(s);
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
  if (w->menu.surface) {
    if (w->keys) menu_key(w, xkb_state_key_get_one_sym(w->keys, code + 8));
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
      if (w->shapes)
        w->shape = wp_cursor_shape_manager_v1_get_pointer(w->shapes, w->pointer);
      wl_pointer_add_listener(w->pointer, &pointer_listener, w);
    }
  } else if (w->pointer) {
    w->pointer_inside = false;
  w->drag_serial = 0;
    if (w->shape) {
      wp_cursor_shape_device_v1_destroy(w->shape);
      w->shape = NULL;
    }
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
  Window *w = d;
  w->ime_inside = true;
  w->ime_h = 0;
  zwp_text_input_v3_enable(i);
  zwp_text_input_v3_commit(i);
}
static void ime_leave(void *d, struct zwp_text_input_v3 *i,
                      struct wl_surface *s) {
  Window *w = d;
  w->ime_inside = false;
  w->composing = false;
  free(w->preedit);
  w->preedit = NULL;
  emit(w, 10, 0, 0, 0, "");
  free(w->commit);
  w->commit = NULL;
}
static void preedit(void *d, struct zwp_text_input_v3 *i, const char *str,
                    int32_t a, int32_t b) {
  Window *w = d;
  w->composing = str && *str;
  free(w->preedit);
  w->preedit = strdup(str ? str : "");
  w->preedit_start = a;
  w->preedit_end = b;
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
  if (w->preedit) {
    emit(w, 10, w->preedit_start, w->preedit_end, 0, w->preedit);
    free(w->preedit);
    w->preedit = NULL;
  }
}

void sw_caret(Window *w, int x, int y, int height) {
  if (!w->ime_inside || !w->input || !w->scale) return;
  x = (int)((int64_t)x * 120 / w->scale);
  y = (int)((int64_t)y * 120 / w->scale);
  height = (int)((int64_t)height * 120 / w->scale) + 1;
  if (x == w->ime_x && y == w->ime_y && height == w->ime_h) return;
  w->ime_x = x;
  w->ime_y = y;
  w->ime_h = height;
  zwp_text_input_v3_set_cursor_rectangle(w->input, x, y, 1, height);
  zwp_text_input_v3_commit(w->input);
}

// The protocol caps the surrounding text at 4000 bytes, on UTF-8 boundaries.
void sw_surrounding(Window *w, const char *text, uint32_t cursor, uint32_t anchor, int password) {
  if (!w->ime_inside || !w->input) return;
  size_t len = strlen(text);
  if (cursor > len || anchor > len) return;
  size_t lo = cursor > 2000 ? cursor - 2000 : 0;
  while (lo && (text[lo] & 0xc0) == 0x80) lo++;
  size_t hi = len - lo > 4000 ? lo + 4000 : len;
  while (hi > lo && (text[hi] & 0xc0) == 0x80) hi--;
  if (password) lo = hi = anchor = cursor = 0;
  if (anchor < lo || anchor > hi) anchor = cursor;
  char buf[4001];
  memcpy(buf, text + lo, hi - lo);
  buf[hi - lo] = 0;
  zwp_text_input_v3_set_content_type(w->input,
      password ? ZWP_TEXT_INPUT_V3_CONTENT_HINT_HIDDEN_TEXT | ZWP_TEXT_INPUT_V3_CONTENT_HINT_SENSITIVE_DATA : 0,
      password ? ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_PASSWORD : ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_NORMAL);
  zwp_text_input_v3_set_surrounding_text(w->input, buf, cursor - lo, anchor - lo);
  zwp_text_input_v3_commit(w->input);
}
static const struct zwp_text_input_v3_listener input_listener = {
    .enter = ime_enter,
    .leave = ime_leave,
    .preedit_string = preedit,
    .commit_string = commit,
    .delete_surrounding_text = delete_text,
    .done = done};
#include "transfer.h"
#include "services.h"
#include "accessibility.h"
static void shm_format(void *d, struct wl_shm *shm, uint32_t format) {
#if __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
  // RGBA bytes already match XBGR on little-endian displays.
  if (format == WL_SHM_FORMAT_XBGR8888)
    ((Window *)d)->supports_xbgr = true;
#endif
}
static const struct wl_shm_listener shm_listener = {shm_format};
static void presentation_clock(void *data, struct wp_presentation *p,
                               uint32_t id) {
  ((Window *)data)->monotonic = id == CLOCK_MONOTONIC;
}
static const struct wp_presentation_listener time_listener = {
    presentation_clock};
static void global(void *d, struct wl_registry *r, uint32_t name,
                   const char *type, uint32_t v) {
  Window *w = d;
#define BIND(field, iface, min, max)                                           \
  if (!w->field && v >= min && !strcmp(type, #iface)) {                        \
    w->field =                                                                 \
        wl_registry_bind(r, name, &iface##_interface, v > max ? max : v);      \
    return;                                                                    \
  }
  if (!w->timing && !strcmp(type, "wp_presentation")) {
    w->timing = wl_registry_bind(r, name, &wp_presentation_interface, 1);
    wp_presentation_add_listener(w->timing, &time_listener, w);
    return;
  }
  BIND(exporter, zxdg_exporter_v2, 1, 1)
  BIND(importer, zxdg_importer_v2, 1, 1)
  BIND(dialogs, xdg_wm_dialog_v1, 1, 1)
  BIND(compositor, wl_compositor, 4, 6)
  BIND(caption.manager, wl_subcompositor, 1, 1)
  if (!w->shm && v >= 1 && !strcmp(type, "wl_shm")) {
    w->shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    wl_shm_add_listener(w->shm, &shm_listener, w);
    return;
  }
  BIND(shapes, wp_cursor_shape_manager_v1, 1, 1)
  BIND(seat, wl_seat, 4, 4)
  BIND(shell, xdg_wm_base, 1, 1)
  BIND(decorations, zxdg_decoration_manager_v1, 1, 1)
  BIND(viewporter, wp_viewporter, 1, 1)
  BIND(scales, wp_fractional_scale_manager_v1, 1, 1)
  BIND(manager, wl_data_device_manager, 1, 3)
  BIND(ime, zwp_text_input_manager_v3, 1, 1)
}
static void removed(void *d, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener registry_listener = {global, removed};
void sw_close(Window *w) {
  if (!w)
    return;
  for (int i = 0; i < 4; i++)
    if (w->clock.feedback[i])
      wp_presentation_feedback_destroy(w->clock.feedback[i]);
  if (w->gpu) {
    if (w->gpu->tick)
      wl_callback_destroy(w->gpu->tick);
    if (w->gpu->timing)
      wl_proxy_wrapper_destroy(w->gpu->timing);
    wl_proxy_wrapper_destroy(w->gpu->wrapped);
    wl_event_queue_destroy(w->gpu->events);
    close(w->gpu->interrupt_fd);
    gpu_drop(w->gpu);
  }
  for (unsigned i = 0; i < w->count; i++)
    free(w->queue[(w->head + i) % 256].text);
  menu_close(w);
  for (int i = 0; i < w->menu.count; ++i) free(w->menu.items[i].label);
  for (int i = 0; i < 3; ++i) discard(&w->menu.buffers[i]);
  free(w->last.text);
  free(w->paste);
  free(w->copy);
  free(w->commit);
  free(w->preedit);
  for (int i = 0; i < 3; i++)
    discard(&w->buffers[i]);
  if (w->theme)
    wl_cursor_theme_destroy(w->theme);
  xkb_state_unref(w->keys);
  xkb_context_unref(w->ctx);
#define DROP(field, iface)                                                     \
  if (w->field)                                                                \
  iface##_destroy(w->field)
  stop_picker(w);
  close_access(w);
  free(w->export_handle);
  DROP(dialog, xdg_dialog_v1);
  DROP(dialogs, xdg_wm_dialog_v1);
  DROP(imported, zxdg_imported_v2);
  DROP(exported, zxdg_exported_v2);
  DROP(exporter, zxdg_exporter_v2);
  DROP(importer, zxdg_importer_v2);
  free(w->caption.title);
  for (int i = 0; i < 3; ++i) discard(&w->caption.buffers[i]);
  DROP(caption.view, wp_viewport);
  DROP(caption.sub, wl_subsurface);
  DROP(caption.surface, wl_surface);
  DROP(caption.manager, wl_subcompositor);
  DROP(frame, wl_callback);
  DROP(input, zwp_text_input_v3);
  DROP(ime, zwp_text_input_manager_v3);
  for (int i = 0; i < TRANSFERS; i++) transfer_close(&w->transfers[i]);
  DROP(drag, wl_data_offer);
  DROP(receiving, wl_data_offer);
  DROP(drag_source, wl_data_source);
  g_free(w->drag_payload);
  DROP(offer, wl_data_offer);
  DROP(pending, wl_data_offer);
  DROP(source, wl_data_source);
  DROP(device, wl_data_device);
  DROP(manager, wl_data_device_manager);
  DROP(touch, wl_touch);
  DROP(keyboard, wl_keyboard);
  DROP(shape, wp_cursor_shape_device_v1);
  DROP(shapes, wp_cursor_shape_manager_v1);
  DROP(pointer, wl_pointer);
  DROP(seat, wl_seat);
  DROP(deco, zxdg_toplevel_decoration_v1);
  DROP(decorations, zxdg_decoration_manager_v1);
  DROP(fractional, wp_fractional_scale_v1);
  DROP(scales, wp_fractional_scale_manager_v1);
  DROP(cursor_view, wp_viewport);
  DROP(viewport, wp_viewport);
  DROP(viewporter, wp_viewporter);
  DROP(top, xdg_toplevel);
  DROP(xdg, xdg_surface);
  DROP(shell, xdg_wm_base);
  DROP(cursor, wl_surface);
  DROP(surface, wl_surface);
  DROP(shm, wl_shm);
  DROP(timing, wp_presentation);
  DROP(compositor, wl_compositor);
  DROP(registry, wl_registry);
  if (w->display)
    wl_display_disconnect(w->display);
  if (w->wake_fd >= 0)
    close(w->wake_fd);
  free(w);
}
void sw_title(Window *w, const char *title) {
  xdg_toplevel_set_title(w->top, title);
  char *copy = strdup(title);
  free(w->caption.title);
  w->caption.title = copy;
  w->caption.dirty = true;
}
Window *sw_open_mode(const char *title, int width, int height, int mode) {
  Window *w = calloc(1, sizeof *w);
  if (!w)
    return NULL;
  for (int i = 0; i < TRANSFERS; i++) w->transfers[i].fd = -1;
  w->caption.mode = mode;
  w->caption.client = true;
  w->clock.trace = getenv("SILVER_TRACE") != NULL;
  w->wake_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  if (w->wake_fd < 0)
    goto fail;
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
  if (w->viewporter)
    w->cursor_view = wp_viewporter_get_viewport(w->viewporter, w->cursor);
  wl_surface_add_listener(w->surface, &surface_listener, w);
  w->xdg = xdg_wm_base_get_xdg_surface(w->shell, w->surface);
  xdg_surface_add_listener(w->xdg, &configure_listener, w);
  w->top = xdg_surface_get_toplevel(w->xdg);
  xdg_toplevel_add_listener(w->top, &top_listener, w);
  sw_title(w, title);
  if (g_strcmp0(getenv("SILVER_ACCESSIBILITY"), "1") == 0) sw_accessibility(w, 1);
  xdg_toplevel_set_app_id(w->top, "org.flurry.silver");
  if (w->decorations) {
    w->deco = zxdg_decoration_manager_v1_get_toplevel_decoration(w->decorations,
                                                                 w->top);
    zxdg_toplevel_decoration_v1_add_listener(w->deco, &deco_listener, w);
    zxdg_toplevel_decoration_v1_set_mode(
        w->deco, mode == DECOR_CLIENT || mode == DECOR_HIDDEN
                     ? ZXDG_TOPLEVEL_DECORATION_V1_MODE_CLIENT_SIDE
                     : ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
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
  if (!w->closed) {
    caption_default(w);
    return w;
  }
fail:
  sw_close(w);
  return NULL;
}
Window *sw_open(const char *title, int width, int height) {
  return sw_open_mode(title, width, height, DECOR_CLIENT);
}
int sw_attach_feed(Window *w, SilverDmaFeed *feed) {
  if (!feed || feed->ready < 0 ||
      !sw_gpu_dma_source(sw_gpu_open(w), &feed->source))
    return 0;
  w->feed = feed;
  return 1;
}

int sw_take_feed(Window *w) {
  int ready = w->feed_ready;
  w->feed_ready = false;
  return ready;
}

int sw_wake_fd(Window *w) { return w->wake_fd; }
enum { WINDOW_FDS = 3 + TRANSFERS };
static bool prepare_window(Window *w, struct pollfd *p, int *ms) {
  if (w->count || w->closed)
    return false;
  if (w->repeat_at) {
    int64_t left = (int64_t)w->repeat_at - (int64_t)sw_now();
    if (left <= 0) {
      key_event(w, w->repeat_key);
      w->repeat_at = sw_now() + w->repeat_ms;
      return false;
    }
    if (*ms < 0 || *ms > left)
      *ms = left;
  }
  p[0] = (struct pollfd){wl_display_get_fd(w->display), POLLIN, 0};
  p[1] = (struct pollfd){w->wake_fd, POLLIN, 0};
  p[2] = (struct pollfd){w->feed ? w->feed->ready : -1, POLLIN, 0};
  for (int i = 0; i < TRANSFERS; i++) {
    Transfer *t = &w->transfers[i];
    p[i + 3] = (struct pollfd){t->fd, t->event ? POLLIN : POLLOUT, 0};
  }
  if (wl_display_prepare_read(w->display) < 0) {
    if (wl_display_dispatch_pending(w->display) < 0)
      w->closed = true;
    return false;
  }
  if (wl_display_flush(w->display) < 0) {
    if (errno != EAGAIN) {
      wl_display_cancel_read(w->display);
      w->closed = true;
      return false;
    }
    p[0].events |= POLLOUT;
  }
  return true;
}

static void finish_window(Window *w, struct pollfd *p, int rc, int err) {
  if (rc > 0 && (p[0].revents & (POLLIN | POLLERR | POLLHUP))) {
    if (wl_display_read_events(w->display) < 0 ||
        wl_display_dispatch_pending(w->display) < 0)
      w->closed = true;
  } else {
    wl_display_cancel_read(w->display);
    if (rc < 0 && err != EINTR)
      w->closed = true;
  }
  for (int i = 0; rc > 0 && i < TRANSFERS; i++)
    if (p[i + 3].revents && p[i + 3].fd == w->transfers[i].fd)
      advance_transfer(w, &w->transfers[i]);
  if (rc > 0 && (p[2].revents & POLLIN) && silver_feed_take(w->feed))
    w->feed_ready = true;
  if (rc > 0 && (p[1].revents & POLLIN)) {
    uint64_t completed;
    (void)read(w->wake_fd, &completed, sizeof completed);
  }
}

// Merge the default GLib context with all prepared Wayland connections.
// Dispatch callbacks only after each read has been completed or cancelled.
void sw_wait_many(Window **windows, size_t n, int ms) {
  if (!n || n > INT32_MAX / WINDOW_FDS)
    return;
  bool services = false;
  for (size_t i = 0; i < n; i++) {
    caption_default(windows[i]);
    menu_paint(windows[i]);
    if (windows[i]->picker || windows[i]->accessibility)
      services = true;
    if (windows[i]->count || windows[i]->closed)
      return;
  }
  GMainContext *ctx = g_main_context_default();
  int priority = G_MAXINT, timeout = -1, extra = 0;
  services = services && g_main_context_acquire(ctx);
  if (services) {
    if (g_main_context_prepare(ctx, &priority))
      ms = 0;
    extra = g_main_context_query(ctx, priority, &timeout, NULL, 0);
  }
  struct pollfd local[WINDOW_FDS + 16];
  size_t count = n * WINDOW_FDS + extra;
  struct pollfd *fds =
      count <= G_N_ELEMENTS(local) ? local : g_new(struct pollfd, count);
  GPollFD *other = (GPollFD *)(fds + n * WINDOW_FDS);
  G_STATIC_ASSERT(sizeof(GPollFD) == sizeof(struct pollfd));
  if (services) {
    int needed = g_main_context_query(ctx, priority, &timeout, other, extra);
    if (needed > extra)
      goto out;
    extra = needed;
    count = n * WINDOW_FDS + extra;
    if (timeout >= 0 && (ms < 0 || timeout < ms))
      ms = timeout;
  }
  for (size_t i = 0; i < n; i++) {
    if (!prepare_window(windows[i], fds + i * WINDOW_FDS, &ms)) {
      for (size_t j = 0; j < i; j++)
        wl_display_cancel_read(windows[j]->display);
      goto out;
    }
  }
  int rc;
  if (n == 1 && windows[0]->wait_deadline && ms != 0) {
    uint64_t now = sw_now_ns(), deadline = windows[0]->wait_deadline;
    uint64_t left = deadline > now ? deadline - now : 0;
    if (ms > 0 && left > (uint64_t)ms * 1000000)
      left = (uint64_t)ms * 1000000;
    struct timespec span = {left / 1000000000, left % 1000000000};
    rc = ppoll(fds, count, &span, NULL);
  } else
    rc = poll(fds, count, ms);
  int err = errno;
  for (size_t i = 0; i < n; i++)
    finish_window(windows[i], fds + i * WINDOW_FDS, rc, err);
  if (services && rc >= 0 && g_main_context_check(ctx, priority, other, extra))
    g_main_context_dispatch(ctx);
out:
  if (fds != local)
    g_free(fds);
  if (services)
    g_main_context_release(ctx);
}
void sw_wait(Window *w, int ms) { sw_wait_many(&w, 1, ms); }
void sw_wait_until(Window *w, uint64_t deadline) {
  w->wait_deadline = deadline;
  sw_wait(w, -1);
  w->wait_deadline = 0;
}
int sw_poll(Window *w, Event *out) {
  sw_wait(w, 0);
  if (w->closed) {
    if (w->failure_reported)
      return 0;
    w->failure_reported = true;
    *out = (Event){.kind = 12};
    return out->kind;
  }
  if (!w->count)
    return 0;
  free(w->last.text);
  *out = w->last = w->queue[w->head];
  if (out->kind == 6) {
    // Wayland timestamps have a compositor-specific epoch and wrap at 2^32 ms.
    uint32_t stamp = (uint32_t)out->detail;
    uint32_t delta = stamp - w->motion_ms;
    uint64_t now = sw_now_ns();
    if (!stamp || !w->motion_ms || delta > 100 ||
        now - w->motion_ns > 100000000) {
      // Anchor a batch at its newest packet so backlogged samples retain
      // their relative timing even if the client reads them all at once.
      uint32_t span = 0;
      for (unsigned i = 1; stamp && i < w->count; ++i) {
        Event *next = &w->queue[(w->head + i) % 256];
        if (next->kind != 6 || (uint32_t)next->detail - stamp > 100)
          break;
        span = (uint32_t)next->detail - stamp;
      }
      w->motion_ns = now - (uint64_t)span * 1000000;
    } else {
      uint64_t t = w->motion_ns + (uint64_t)delta * 1000000;
      w->motion_ns = t > now ? now : t;
    }
    w->motion_ms = stamp;
  }
  w->head = (w->head + 1) % 256;
  w->count--;
  return out->kind;
}

// Borrow the display and surface for a dedicated EGL client. The client must
// destroy its EGL surface before sw_close and cannot mix presenters.
struct wl_display *sw_egl_display(Window *w) { return w->display; }
struct wl_surface *sw_egl_surface(Window *w) {
  if (w->gpu || w->frame) return NULL;
  gpu_configure(w);
  return w->surface;
}
