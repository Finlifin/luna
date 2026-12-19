// A desynchronized title surface keeps the content swapchain, input coordinates
// and frame callbacks independent of caption hover and title changes.
enum { DECOR_SYSTEM, DECOR_CLIENT, DECOR_HIDDEN, DECOR_AUTO };
enum { CAPTION_HEIGHT = 36, EDGE = 4 };
enum { CAPTION_NONE, CAPTION_CLOSE, CAPTION_ZOOM, CAPTION_MIN };
typedef struct {
  struct wl_subcompositor *manager;
  struct wl_subsurface *sub;
  struct wl_surface *surface;
  struct wp_viewport *view;
  Buffer buffers[3];
  char *title;
  int normal_w, normal_h;
  int mode, height, over, down;
  uint32_t click_time, edge;
  int click_x, click_y;
  bool managed, client, dirty, inside, touching, activated, maximized, fullscreen;
  bool next_maximized, next_fullscreen, next_activated;
} Caption;
