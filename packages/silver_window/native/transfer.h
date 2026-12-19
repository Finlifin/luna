// One window owns all pending descriptors. Poll in the same loop as Wayland
// so neither a stalled reader nor a slow drag source can block redraw.
enum { PASTE_READY = 13, FILE_READY = 14, DROP_TEXT = 19, DRAG_DONE = 20 };
static const char mime[] = "text/plain;charset=utf-8";
static const char uris[] = "text/uri-list";

static void transfer_close(Transfer *t) {
  if (t->fd >= 0)
    close(t->fd);
  free(t->data);
  *t = (Transfer){.fd = -1};
}

static bool begin_receive(Transfer *t, struct wl_data_offer *o,
                          const char *type, int event) {
  int f[2];
  if (!o || !type || t->fd >= 0 || pipe2(f, O_CLOEXEC))
    return false;
  if (fcntl(f[0], F_SETFL, O_NONBLOCK) < 0) {
    close(f[0]);
    close(f[1]);
    return false;
  }
  wl_data_offer_receive(o, type, f[1]);
  close(f[1]);
  *t = (Transfer){.fd = f[0], .event = event};
  return true;
}

// 1 is EOF, 0 would block, -1 fails the entire transfer. Never return a
// truncated prefix as a successful paste.
static int read_chunk(Transfer *t) {
  if (t->capacity == t->used) {
    size_t n = t->capacity ? t->capacity * 2 : 16384;
    if (n > 256 * 1024 * 1024) {
      // A payload exactly at the limit still needs its EOF probe.
      char byte;
      ssize_t last = read(t->fd, &byte, 1);
      if (last == 0)
        return 1;
      return last < 0 && (errno == EAGAIN || errno == EINTR) ? 0 : -1;
    }
    char *data = realloc(t->data, n + 1);
    if (!data)
      return -1;
    t->data = data;
    t->capacity = n;
  }
  ssize_t n = read(t->fd, t->data + t->used, t->capacity - t->used);
  if (n < 0)
    return errno == EAGAIN || errno == EINTR ? 0 : -1;
  if (memchr(t->data + t->used, 0, (size_t)n))
    return -1;
  t->used += n;
  t->data[t->used] = 0;
  return n == 0;
}

static void offer_files(Window *w, const char *list) {
  char **items = g_uri_list_extract_uris(list);
  for (int i = 0; items && items[i] && w->count < 255; i++) {
    char *host = NULL;
    char *path = g_filename_from_uri(items[i], &host, NULL);
    if (path && (!host || !*host || !g_ascii_strcasecmp(host, "localhost")) &&
        g_utf8_validate(path, -1, NULL))
      emit(w, FILE_READY, 0, 0, 0, path);
    g_free(host);
    g_free(path);
  }
  g_strfreev(items);
}

static void advance_transfer(Window *w, Transfer *t) {
  if (t->event) {
    int result = read_chunk(t);
    if (!result)
      return;
    if (t->event == PASTE_READY)
      emit(w, PASTE_READY, result > 0, w->paste_token, 0,
           result > 0 ? t->data : NULL);
    else {
      if (result > 0 && t->event == DROP_TEXT) {
        if (g_utf8_validate(t->data, -1, NULL))
          emit(w, DROP_TEXT, w->drop_x, w->drop_y, 0, t->data);
        else
          result = -1;
      } else if (result > 0)
        offer_files(w, t->data);
      if (w->receiving) {
        if (result > 0 && wl_data_offer_get_version(w->receiving) >= 3)
          wl_data_offer_finish(w->receiving);
        wl_data_offer_destroy(w->receiving);
        w->receiving = NULL;
      }
    }
    transfer_close(t);
    return;
  }
  // Do not install process-wide signal handlers in a GUI library.
  sigset_t mask, old, pending;
  sigemptyset(&mask);
  sigaddset(&mask, SIGPIPE);
  if (pthread_sigmask(SIG_BLOCK, &mask, &old)) {
    transfer_close(t);
    return;
  }
  sigpending(&pending);
  ssize_t n = write(t->fd, t->data + t->used, t->capacity - t->used);
  int e = errno;
  if (n < 0 && e == EPIPE && !sigismember(&pending, SIGPIPE))
    sigtimedwait(&mask, NULL, &(struct timespec){0});
  pthread_sigmask(SIG_SETMASK, &old, NULL);
  if (n < 0 && (e == EAGAIN || e == EINTR))
    return;
  if (n > 0)
    t->used += n;
  if (n <= 0 || t->used == t->capacity)
    transfer_close(t);
}

static void target(void *d, struct wl_data_source *s, const char *type) {}
static void send_copy(void *d, struct wl_data_source *s, const char *type,
                      int fd) {
  Window *w = d;
  const char *payload = w->source == s        ? w->copy
                        : w->drag_source == s ? w->drag_payload
                                              : NULL;
  if (payload && fcntl(fd, F_SETFL, O_NONBLOCK) >= 0) {
    for (int i = 2; i < TRANSFERS; i++) {
      Transfer *t = &w->transfers[i];
      if (t->fd >= 0)
        continue;
      char *snapshot = strdup(payload);
      if (!snapshot)
        break;
      *t = (Transfer){.fd = fd, .data = snapshot, .capacity = strlen(snapshot)};
      advance_transfer(w, t);
      return;
    }
  }
  close(fd);
}
static void drag_complete(Window *w, struct wl_data_source *s, bool success) {
  if (w->drag_source != s)
    return;
  g_clear_pointer(&w->drag_payload, g_free);
  w->drag_source = NULL;
  emit(w, DRAG_DONE, success, 0, 0, NULL);
}
static void drag_finished(void *d, struct wl_data_source *s) {
  drag_complete(d, s, true);
  wl_data_source_destroy(s);
}
static void source_action(void *d, struct wl_data_source *s, uint32_t action) {}
static void source_drop(void *d, struct wl_data_source *s) {}
static void cancelled(void *d, struct wl_data_source *s) {
  Window *w = d;
  if (w->source == s)
    w->source = NULL;
  else
    drag_complete(w, s, false);
  wl_data_source_destroy(s);
}
static const struct wl_data_source_listener source_listener = {
    .target = target,
    .send = send_copy,
    .cancelled = cancelled,
    .dnd_drop_performed = source_drop,
    .dnd_finished = drag_finished,
    .action = source_action};

static char *drag_data(const char *data, bool file) {
  if (!data || !*data || !g_utf8_validate(data, -1, NULL))
    return NULL;
  if (!file)
    return g_strdup(data);
  char *absolute = g_canonicalize_filename(data, NULL);
  char *uri = g_filename_to_uri(absolute, NULL, NULL);
  g_free(absolute);
  if (!uri)
    return NULL;
  char *list = g_strconcat(uri, "\r\n", NULL);
  g_free(uri);
  return list;
}
int sw_drag(Window *w, const char *data, int file) {
  if (!w->device || !w->drag_serial || w->drag_source ||
      wl_data_device_manager_get_version(w->manager) < 3)
    return 0;
  char *payload = drag_data(data, file);
  if (!payload)
    return 0;
  struct wl_data_source *s =
      wl_data_device_manager_create_data_source(w->manager);
  if (!s) {
    g_free(payload);
    return 0;
  }
  w->drag_source = s;
  w->drag_payload = payload;
  wl_data_source_add_listener(s, &source_listener, w);
  wl_data_source_offer(s, file ? uris : mime);
  if (!file)
    wl_data_source_offer(s, "text/plain");
  wl_data_source_set_actions(s, WL_DATA_DEVICE_MANAGER_DND_ACTION_COPY);
  wl_data_device_start_drag(w->device, s, w->surface, NULL, w->drag_serial);
  w->drag_serial = 0;
  wl_display_flush(w->display);
  return 1;
}

static void offered(void *d, struct wl_data_offer *o, const char *type) {
  Window *w = d;
  if (o != w->pending)
    return;
  if (!g_ascii_strcasecmp(type, mime))
    w->pending_text = mime;
  if (!strcmp(type, "text/plain") && !w->pending_text)
    w->pending_text = "text/plain";
  if (!strcmp(type, uris))
    w->pending_files = true;
}
static void offer_action(void *d, struct wl_data_offer *o, uint32_t action) {}
static const struct wl_data_offer_listener offer_listener = {
    .offer = offered, .source_actions = offer_action, .action = offer_action};
static void new_offer(void *d, struct wl_data_device *dev,
                      struct wl_data_offer *o) {
  Window *w = d;
  if (w->pending)
    wl_data_offer_destroy(w->pending);
  w->pending = o;
  w->pending_text = NULL;
  w->pending_files = false;
  wl_data_offer_add_listener(o, &offer_listener, w);
}
static void selection(void *d, struct wl_data_device *dev,
                      struct wl_data_offer *o) {
  Window *w = d;
  if (w->offer)
    wl_data_offer_destroy(w->offer);
  w->offer = o;
  w->text_type = o && o == w->pending ? w->pending_text : NULL;
  if (o == w->pending)
    w->pending = NULL;
}
static void drag_end(void *d, struct wl_data_device *dev) {
  Window *w = d;
  if (w->drag)
    wl_data_offer_destroy(w->drag);
  w->drag = NULL;
}
static void drag_enter(void *d, struct wl_data_device *dev, uint32_t serial,
                       struct wl_surface *s, wl_fixed_t x, wl_fixed_t y,
                       struct wl_data_offer *o) {
  Window *w = d;
  drag_end(w, dev);
  if (!o)
    return;
  const char *type = (w->pending_files && w->accept_files) ? uris
                     : w->accept_text                      ? w->pending_text
                                                           : NULL;
  bool accept =
      s == w->surface && o == w->pending && type && w->transfers[1].fd < 0;
  if (accept) {
    w->drag_type = type;
    w->drop_x = pixels(wl_fixed_to_int(x), w->scale);
    w->drop_y = pixels(wl_fixed_to_int(y), w->scale);
    if (wl_data_offer_get_version(o) >= 3)
      wl_data_offer_set_actions(o, WL_DATA_DEVICE_MANAGER_DND_ACTION_COPY,
                                WL_DATA_DEVICE_MANAGER_DND_ACTION_COPY);
  }
  wl_data_offer_accept(o, serial, accept ? type : NULL);
  if (o == w->pending)
    w->pending = NULL;
  if (accept)
    w->drag = o;
  else
    wl_data_offer_destroy(o);
}
static void drag_motion(void *d, struct wl_data_device *dev, uint32_t time,
                        wl_fixed_t x, wl_fixed_t y) {
  Window *w = d;
  if (!w->drag)
    return;
  w->drop_x = pixels(wl_fixed_to_int(x), w->scale);
  w->drop_y = pixels(wl_fixed_to_int(y), w->scale);
}
static void dropped(void *d, struct wl_data_device *dev) {
  Window *w = d;
  if (begin_receive(&w->transfers[1], w->drag, w->drag_type,
                    w->drag_type == uris ? FILE_READY : DROP_TEXT)) {
    w->receiving = w->drag;
    w->drag = NULL;
  }
  drag_end(w, dev);
}
static const struct wl_data_device_listener device_listener = {
    new_offer, drag_enter, drag_end, drag_motion, dropped, selection};

void sw_accept_text(Window *w, int enabled) { w->accept_text = enabled; }
void sw_accept_files(Window *w, int enabled) { w->accept_files = enabled; }
int sw_copy(Window *w, const char *str) {
  if (!w->device || !w->serial)
    return 0;
  char *next = strdup(str);
  if (!next)
    return 0;
  if (w->source)
    wl_data_source_destroy(w->source);
  free(w->copy);
  w->copy = next;
  w->source = wl_data_device_manager_create_data_source(w->manager);
  wl_data_source_add_listener(w->source, &source_listener, w);
  wl_data_source_offer(w->source, mime);
  wl_data_source_offer(w->source, "text/plain");
  wl_data_device_set_selection(w->device, w->source, w->serial);
  wl_display_flush(w->display);
  return 1;
}

int sw_request_paste(Window *w) {
  if (w->transfers[0].fd >= 0)
    return 0;
  if (!w->source &&
      !begin_receive(&w->transfers[0], w->offer, w->text_type, PASTE_READY))
    return 0;
  w->paste_token = w->paste_token == INT32_MAX ? 1 : w->paste_token + 1;
  if (w->source)
    emit(w, PASTE_READY, 1, w->paste_token, 0, w->copy);
  return w->paste_token;
}
const char *sw_event_text(Window *w) { return w->last.text; }

const char *sw_paste(Window *w) {
  if (w->source)
    return w->copy;
  Transfer t = {.fd = -1};
  if (!begin_receive(&t, w->offer, w->text_type, PASTE_READY))
    return NULL;
  wl_display_flush(w->display);
  struct pollfd p = {t.fd, POLLIN, 0};
  int result = 0;
  while (!result && poll(&p, 1, 500) > 0)
    result = read_chunk(&t);
  free(w->paste);
  w->paste = NULL;
  if (result == 1) {
    w->paste = t.data;
    t.data = NULL;
  }
  transfer_close(&t);
  return w->paste;
}
