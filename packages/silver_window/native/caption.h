static int button_width(Window *w) { return w->w >= 132 ? 44 : w->w / 3; }

static void caption_configure(Window *w) {
  Caption *c = &w->caption;
  // Some compositors leave the restored size up to the client.
  bool was_normal = !c->maximized && !c->fullscreen;
  bool normal = !c->next_maximized && !c->next_fullscreen;
  if (was_normal && !normal) {
    c->normal_w = w->w;
    c->normal_h = w->h;
  }
  if (!was_normal && normal) {
    if (!w->next_w && c->normal_w)
      w->w = c->normal_w;
    if (!w->next_h && c->normal_h)
      w->h = c->normal_h;
  }
  c->activated = c->next_activated;
  c->maximized = c->next_maximized;
  c->fullscreen = c->next_fullscreen;
  bool enabled = c->mode == DECOR_CLIENT || c->mode == DECOR_AUTO;
  bool show = enabled && c->client && c->manager && !c->fullscreen;
  int h = show ? CAPTION_HEIGHT : 0;
  if (w->next_h > 0 && h + 1 >= w->next_h)
    h = 0;
  if (w->next_w > 0)
    w->w = w->next_w;
  if (w->next_h > 0)
    w->h = w->next_h - h;
  if (h && !c->surface) {
    c->surface = wl_compositor_create_surface(w->compositor);
    c->sub =
        wl_subcompositor_get_subsurface(c->manager, c->surface, w->surface);
    wl_subsurface_set_desync(c->sub);
    wl_subsurface_set_position(c->sub, 0, -CAPTION_HEIGHT);
    if (w->viewporter)
      c->view = wp_viewporter_get_viewport(w->viewporter, c->surface);
  } else if (!h && c->height) {
    wl_surface_attach(c->surface, NULL, 0, 0);
    wl_surface_commit(c->surface);
    c->over = c->down = c->edge = 0;
    c->inside = c->touching = false;
  }
  c->height = h;
  c->dirty = h != 0;
  if (w->xdg && enabled)
    xdg_surface_set_window_geometry(w->xdg, 0, -h, w->w, w->h + h);
}

static Buffer *caption_buffer(Window *w) {
  for (int i = 0; i < 3; ++i)
    if (!w->caption.buffers[i].busy)
      return &w->caption.buffers[i];
  return NULL;
}

typedef struct {
  uint32_t width, height, stride, hover, pressed, active, maximized, scale;
  const char *title;
} CaptionInfo;

int sw_caption_info(Window *w, CaptionInfo *out, int refresh) {
  Caption *c = &w->caption;
  if (!c->height || w->closed)
    return 0;
  if (refresh)
    c->dirty = true;
  if (!c->dirty || !caption_buffer(w))
    return 0;
  *out = (CaptionInfo){sw_width(w),
                       pixels(c->height, w->scale),
                       pixels(button_width(w), w->scale),
                       c->over,
                       c->down,
                       c->activated,
                       c->maximized,
                       w->scale,
                       c->title};
  return 1;
}

int sw_caption_present(Window *w, const uint8_t *rgba, int width, int height) {
  Caption *c = &w->caption;
  if (!rgba || !c->height || width != sw_width(w) ||
      height != pixels(c->height, w->scale) || width <= 0 || height <= 0 ||
      (int64_t)width * height > 33554432)
    return 0;
  Buffer *b = caption_buffer(w);
  if (!b || !allocate(w, b, width, height, w->supports_xbgr))
    return 0;
  if (b->xbgr)
    memcpy(b->pixels, rgba, (size_t)width * height * 4);
  else
    for (int i = 0; i < width * height; i++) {
      uint32_t pixel;
      memcpy(&pixel, rgba + 4 * i, sizeof pixel);
      b->pixels[i] = swap_rb(pixel);
    }
  if (c->view)
    wp_viewport_set_destination(c->view, w->w, c->height);
  else
    wl_surface_set_buffer_scale(c->surface, w->scale / 120);
  wl_surface_attach(c->surface, b->buffer, 0, 0);
  wl_surface_damage_buffer(c->surface, 0, 0, width, height);
  b->busy = true;
  wl_surface_commit(c->surface);
  c->dirty = false;
  return 1;
}

static int caption_hit(Window *w, int x, int y) {
  int stride = button_width(w);
  if (!stride || x < 0 || y < 0 || x >= w->w || y >= w->caption.height)
    return 0;
  int index = (w->w - 1 - x) / stride;
  return index < 3 ? index + 1 : 0;
}

static uint32_t resize_edge(Window *w, bool title, int x, int y) {
  if (!w->caption.height || w->caption.maximized)
    return 0;
  uint32_t edge = 0;
  if (x < EDGE)
    edge = XDG_TOPLEVEL_RESIZE_EDGE_LEFT;
  else if (x >= w->w - EDGE)
    edge = XDG_TOPLEVEL_RESIZE_EDGE_RIGHT;
  if (title && y < EDGE)
    edge |= XDG_TOPLEVEL_RESIZE_EDGE_TOP;
  else if (!title && y >= w->h - EDGE)
    edge |= XDG_TOPLEVEL_RESIZE_EDGE_BOTTOM;
  return edge;
}

static uint32_t edge_cursor(uint32_t edge) {
  switch (edge) {
  case XDG_TOPLEVEL_RESIZE_EDGE_TOP:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_N_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_BOTTOM:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_S_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_LEFT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_W_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_RIGHT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_E_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_TOP_LEFT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_NW_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_TOP_RIGHT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_NE_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_BOTTOM_LEFT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_SW_RESIZE;
  case XDG_TOPLEVEL_RESIZE_EDGE_BOTTOM_RIGHT:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_SE_RESIZE;
  default:
    return WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT;
  }
}

static void caption_motion(Window *w, bool title, int x, int y) {
  Caption *c = &w->caption;
  uint32_t edge = resize_edge(w, title, x, y);
  if (edge != c->edge) {
    c->edge = edge;
    apply_cursor(w);
  }
  int over = title && !edge ? caption_hit(w, x, y) : 0;
  if (over != c->over) {
    c->over = over;
    c->dirty = true;
  }
}

static void toggle_maximized(Window *w) {
  if (w->caption.maximized)
    xdg_toplevel_unset_maximized(w->top);
  else
    xdg_toplevel_set_maximized(w->top);
}

static bool caption_button(Window *w, bool title, uint32_t serial,
                           uint32_t time, uint32_t button, bool pressed) {
  Caption *c = &w->caption;
  if (!c->height)
    return false;
  if (button == 272 && pressed && c->edge) {
    xdg_toplevel_resize(w->top, w->seat, serial, c->edge);
    return true;
  }
  if (!title)
    return false;
  if (button == 273 && pressed) {
    xdg_toplevel_show_window_menu(w->top, w->seat, serial, w->x, w->y);
    return true;
  }
  if (button != 272)
    return true;
  c->dirty = true;
  if (pressed) {
    c->down = c->over;
    if (c->down) {
      c->click_time = 0;
      return true;
    }
    if (c->click_time && time - c->click_time < 400 &&
        abs(w->x - c->click_x) < 6 && abs(w->y - c->click_y) < 6) {
      c->click_time = 0;
      toggle_maximized(w);
    } else {
      c->click_time = time;
      c->click_x = w->x;
      c->click_y = w->y;
      xdg_toplevel_move(w->top, w->seat, serial);
    }
  } else {
    int action = c->down;
    c->down = 0;
    if (action == c->over) {
      if (action == CAPTION_CLOSE)
        close_window(w, w->top);
      if (action == CAPTION_ZOOM)
        toggle_maximized(w);
      if (action == CAPTION_MIN)
        xdg_toplevel_set_minimized(w->top);
    }
  }
  return true;
}
