// Menu items dispatch through the same key or text path as the application.
// The compositor places and grabs this surface independently of the swapchain.
int sw_menu_item(Window *w, const char *label, int sym, int mods) {
  Popup *m = &w->menu;
  if (!label || !*label || !sym || m->surface ||
      m->count >= (int)G_N_ELEMENTS(m->items))
    return 0;
  char *copy = strdup(label);
  if (!copy)
    return 0;
  m->items[m->count++] = (MenuItem){copy, sym, mods};
  return 1;
}

static void menu_close(Window *w) {
  Popup *m = &w->menu;
  if (!m->surface)
    return;
  if (m->role)
    xdg_popup_destroy(m->role);
  if (m->xdg)
    xdg_surface_destroy(m->xdg);
  if (m->view)
    wp_viewport_destroy(m->view);
  wl_surface_destroy(m->surface);
  m->role = NULL;
  m->surface = NULL;
  m->xdg = NULL;
  m->view = NULL;
  m->ready = m->inside = m->dirty = false;
  w->repeat_at = 0;
}

static void menu_activate(Window *w, int i) {
  Popup *m = &w->menu;
  menu_close(w);
  if (i < 0 || i >= m->count)
    return;
  MenuItem item = m->items[i];
  if (item.mods < 0) {
    char text[8] = {0};
    g_unichar_to_utf8(item.sym, text);
    emit(w, 4, 0, 0, 0, text);
  } else {
    emit(w, 3, item.sym, item.mods, 0, NULL);
  }
}

enum { MENU_ROW = 32, MENU_PAD = 5, MENU_WIDTH = 216 };

static void menu_paint(Window *w) {
  Popup *m = &w->menu;
  if (!m->dirty || !m->ready)
    return;
  int width = pixels(MENU_WIDTH, w->scale),
      height = pixels(m->height, w->scale);
  if (width < 1 || height < 1 || (int64_t)width * height > 33554432)
    return;
  Buffer *b = NULL;
  for (int i = 0; i < 3; i++)
    if (!m->buffers[i].busy) {
      b = &m->buffers[i];
      break;
    }
  if (!b || !allocate(w, b, width, height, false))
    return;
  cairo_t *cr = shell_canvas(b, w->scale);
  cairo_set_source_rgb(cr, .34, .39, .47);
  cairo_paint(cr);
  cairo_set_source_rgb(cr, .105, .13, .18);
  cairo_rectangle(cr, 1, 1, MENU_WIDTH - 2, m->height - 2);
  cairo_fill(cr);
  for (int i = 0; i < m->count; i++) {
    int y = MENU_PAD + i * MENU_ROW;
    if (m->hover == i) {
      cairo_set_source_rgb(cr, .14, .30, .34);
      cairo_rectangle(cr, MENU_PAD, y, MENU_WIDTH - 2 * MENU_PAD, MENU_ROW);
      cairo_fill(cr);
    }
    cairo_set_source_rgb(cr, .9, .94, .99);
    shell_text(cr, m->items[i].label, 16, y, MENU_WIDTH - 32, MENU_ROW);
  }
  cairo_destroy(cr);
  if (m->view)
    wp_viewport_set_destination(m->view, MENU_WIDTH, m->height);
  else
    wl_surface_set_buffer_scale(m->surface, w->scale / 120);
  wl_surface_attach(m->surface, b->buffer, 0, 0);
  wl_surface_damage_buffer(m->surface, 0, 0, width, height);
  b->busy = true;
  wl_surface_commit(m->surface);
  m->dirty = false;
}

static void menu_configure(void *data, struct xdg_surface *s, uint32_t serial) {
  Window *w = data;
  xdg_surface_ack_configure(s, serial);
  w->menu.ready = true;
  menu_paint(w);
}
static void menu_done(void *data, struct xdg_popup *role) { menu_close(data); }
static void menu_position(void *data, struct xdg_popup *role, int32_t x,
                          int32_t y, int32_t width, int32_t height) {}
static const struct xdg_popup_listener popup_events = {
    .configure = menu_position, .popup_done = menu_done};
static const struct xdg_surface_listener menu_events = {.configure =
                                                            menu_configure};

static bool menu_open(Window *w, uint32_t serial) {
  Popup *m = &w->menu;
  if (!m->count || m->surface)
    return false;
  m->surface = wl_compositor_create_surface(w->compositor);
  if (!m->surface)
    return false;
  if (w->viewporter)
    m->view = wp_viewporter_get_viewport(w->viewporter, m->surface);
  m->xdg = xdg_wm_base_get_xdg_surface(w->shell, m->surface);
  struct xdg_positioner *pos = xdg_wm_base_create_positioner(w->shell);
  m->height = MENU_ROW * m->count + MENU_PAD * 2;
  xdg_positioner_set_size(pos, MENU_WIDTH, m->height);
  xdg_positioner_set_anchor_rect(pos, CLAMP(w->x, 0, w->w - 1),
                                 CLAMP(w->y, 0, w->h - 1) + w->caption.height,
                                 1, 1);
  xdg_positioner_set_anchor(pos, XDG_POSITIONER_ANCHOR_BOTTOM_RIGHT);
  xdg_positioner_set_gravity(pos, XDG_POSITIONER_GRAVITY_BOTTOM_RIGHT);
  xdg_positioner_set_constraint_adjustment(
      pos, XDG_POSITIONER_CONSTRAINT_ADJUSTMENT_FLIP_X |
               XDG_POSITIONER_CONSTRAINT_ADJUSTMENT_FLIP_Y |
               XDG_POSITIONER_CONSTRAINT_ADJUSTMENT_SLIDE_X |
               XDG_POSITIONER_CONSTRAINT_ADJUSTMENT_SLIDE_Y);
  m->role = xdg_surface_get_popup(m->xdg, w->xdg, pos);
  xdg_positioner_destroy(pos);
  xdg_popup_add_listener(m->role, &popup_events, w);
  xdg_surface_add_listener(m->xdg, &menu_events, w);
  if (serial && w->seat)
    xdg_popup_grab(m->role, w->seat, serial);
  m->dirty = true;
  m->hover = -1;
  w->repeat_at = 0;
  wl_surface_commit(m->surface);
  return true;
}

static void menu_hover(Window *w, int x, int y) {
  Popup *m = &w->menu;
  int row =
      x >= 0 && x < MENU_WIDTH && y >= MENU_PAD && y < m->height - MENU_PAD
          ? (y - MENU_PAD) / MENU_ROW
          : -1;
  if (m->hover != row) {
    m->hover = row;
    m->dirty = true;
  }
}

static void menu_key(Window *w, uint32_t sym) {
  Popup *m = &w->menu;
  if (sym == XKB_KEY_Escape)
    menu_close(w);
  else if (sym == XKB_KEY_Return || sym == XKB_KEY_KP_Enter)
    menu_activate(w, m->hover);
  else if (sym == XKB_KEY_Down || sym == XKB_KEY_Up) {
    if (sym == XKB_KEY_Down)
      m->hover = (m->hover + 1) % m->count;
    else
      m->hover = m->hover <= 0 ? m->count - 1 : m->hover - 1;
    m->dirty = true;
  }
}
