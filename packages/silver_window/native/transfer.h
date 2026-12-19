// One window owns all pending descriptors. Poll in the same loop as Wayland
// so neither a stalled reader nor a slow drag source can block redraw.
enum { PASTE_READY = 13, FILE_READY = 14 };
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
    if (n > 256 * 1024 * 1024)
      return -1;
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
    else if (result > 0)
      offer_files(w, t->data);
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
  if (w->copy && w->source == s && fcntl(fd, F_SETFL, O_NONBLOCK) >= 0) {
    for (int i = 2; i < TRANSFERS; i++) {
      Transfer *t = &w->transfers[i];
      if (t->fd >= 0)
        continue;
      char *snapshot = strdup(w->copy);
      if (!snapshot)
        break;
      *t = (Transfer){.fd = fd, .data = snapshot, .capacity = strlen(snapshot)};
      advance_transfer(w, t);
      return;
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
static const struct wl_data_offer_listener offer_listener = {.offer = offered};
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
  bool accept = s == w->surface && o == w->pending && w->pending_files &&
                w->accept_files && w->transfers[1].fd < 0;
  wl_data_offer_accept(o, serial, accept ? uris : NULL);
  if (o == w->pending)
    w->pending = NULL;
  if (accept)
    w->drag = o;
  else
    wl_data_offer_destroy(o);
}
static void drag_motion(void *d, struct wl_data_device *dev, uint32_t time,
                        wl_fixed_t x, wl_fixed_t y) {}
static void dropped(void *d, struct wl_data_device *dev) {
  Window *w = d;
  begin_receive(&w->transfers[1], w->drag, uris, FILE_READY);
  drag_end(w, dev);
}
static const struct wl_data_device_listener device_listener = {
    new_offer, drag_enter, drag_end, drag_motion, dropped, selection};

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
