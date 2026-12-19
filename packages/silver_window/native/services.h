// The UI thread owns the default context. File chooser callbacks enqueue
// ordinary window events and never call back into Flurry synchronously.
enum { FILE_CANCELLED = 15, FILE_FAILED, SAVE_READY };
struct Picker {
  Window *window;
  XdpPortal *portal;
  GCancellable *cancel;
  bool save;
};
static void portal_response(Window *w, GVariant *result, GError *error,
                            bool save) {
  if (!result) {
    int kind = g_error_matches(error, G_IO_ERROR, G_IO_ERROR_CANCELLED)
                   ? FILE_CANCELLED
                   : FILE_FAILED;
    emit(w, kind, 0, 0, 0, NULL);
    return;
  }
  GVariant *files =
      g_variant_lookup_value(result, "uris", G_VARIANT_TYPE_STRING_ARRAY);
  unsigned before = w->count;
  if (files) {
    GVariantIter it;
    g_variant_iter_init(&it, files);
    const char *uri;
    while (g_variant_iter_next(&it, "&s", &uri) && w->count < 255) {
      char *host = NULL;
      char *path = g_filename_from_uri(uri, &host, NULL);
      if (path && (!host || !*host || !g_ascii_strcasecmp(host, "localhost")) &&
          g_utf8_validate(path, -1, NULL))
        emit(w, save ? SAVE_READY : FILE_READY, 0, 0, 0, path);
      g_free(host);
      g_free(path);
    }
    g_variant_unref(files);
  }
  if (before == w->count)
    emit(w, FILE_FAILED, 0, 0, 0, NULL);
}
static void picked(GObject *obj, GAsyncResult *res, gpointer data) {
  struct Picker *p = data;
  GError *error = NULL;
  GVariant *result = p->save
                         ? xdp_portal_save_file_finish(p->portal, res, &error)
                         : xdp_portal_open_file_finish(p->portal, res, &error);
  if (p->window) {
    p->window->picker = NULL;
    portal_response(p->window, result, error, p->save);
  }
  if (result)
    g_variant_unref(result);
  g_clear_error(&error);
  g_object_unref(p->cancel);
  g_object_unref(p->portal);
  g_free(p);
}

int sw_choose(Window *w, const char *title, int mode, const char *pattern) {
  if (w->picker)
    return 1;
  if (w->closed || mode < 0 || mode > 3)
    return 0;
  struct Picker *p = g_new0(struct Picker, 1);
  p->window = w;
  p->save = mode == 1;
  p->portal = xdp_portal_new();
  if (!p->portal) {
    g_free(p);
    return 0;
  }
  p->cancel = g_cancellable_new();
  w->picker = p;
  GVariant *filters = NULL;
  if (pattern && *pattern && mode != 3) {
    GVariantBuilder b;
    GVariantBuilder choices;
    g_variant_builder_init(&choices, G_VARIANT_TYPE("a(us)"));
    g_variant_builder_add(&choices, "(us)", 0u, pattern);
    g_variant_builder_init(&b, G_VARIANT_TYPE("a(sa(us))"));
    g_variant_builder_add(&b, "(sa(us))", pattern, &choices);
    filters = g_variant_ref_sink(g_variant_builder_end(&b));
  }
  if (p->save)
    xdp_portal_save_file(p->portal, NULL, title, NULL, NULL, NULL, filters,
                         NULL, NULL, XDP_SAVE_FILE_FLAG_NONE, p->cancel, picked,
                         p);
  else
    xdp_portal_open_file(p->portal, NULL, title, filters, NULL, NULL,
                         mode == 3   ? XDP_OPEN_FILE_FLAG_DIRECTORY
                         : mode == 2 ? XDP_OPEN_FILE_FLAG_MULTIPLE
                                     : XDP_OPEN_FILE_FLAG_NONE,
                         p->cancel, picked, p);
  if (filters)
    g_variant_unref(filters);
  return 1;
}
static void stop_picker(Window *w) {
  if (!w->picker)
    return;
  w->picker->window = NULL;
  g_cancellable_cancel(w->picker->cancel);
  w->picker = NULL;
}

static void exported_handle(void *data, struct zxdg_exported_v2 *obj,
                            const char *token) {
  Window *w = data;
  free(w->export_handle);
  w->export_handle = strdup(token);
}
static const struct zxdg_exported_v2_listener export_events = {exported_handle};
static void lost_parent(void *data, struct zxdg_imported_v2 *obj) {
  Window *w = data;
  if (w->imported == obj) {
    w->imported = NULL;
    if (w->dialog)
      xdg_dialog_v1_unset_modal(w->dialog);
  }
  zxdg_imported_v2_destroy(obj);
}
static const struct zxdg_imported_v2_listener import_events = {lost_parent};

// Wayland proxies cannot be passed between the windows' separate displays.
int sw_parent(Window *w, Window *parent, int modal) {
  if (!parent) {
    if (w->imported)
      zxdg_imported_v2_destroy(w->imported);
    w->imported = NULL;
    if (w->dialog)
      xdg_dialog_v1_unset_modal(w->dialog);
    return 1;
  }
  if (parent == w || !parent->exporter || !w->importer ||
      (modal && !w->dialogs))
    return 0;
  if (!parent->exported) {
    parent->exported =
        zxdg_exporter_v2_export_toplevel(parent->exporter, parent->surface);
    zxdg_exported_v2_add_listener(parent->exported, &export_events, parent);
    if (wl_display_roundtrip(parent->display) < 0)
      return 0;
  }
  if (!parent->export_handle)
    return 0;
  if (w->imported)
    zxdg_imported_v2_destroy(w->imported);
  w->imported =
      zxdg_importer_v2_import_toplevel(w->importer, parent->export_handle);
  zxdg_imported_v2_add_listener(w->imported, &import_events, w);
  zxdg_imported_v2_set_parent_of(w->imported, w->surface);
  if (modal) {
    if (!w->dialog)
      w->dialog = xdg_wm_dialog_v1_get_xdg_dialog(w->dialogs, w->top);
    xdg_dialog_v1_set_modal(w->dialog);
  } else if (w->dialog)
    xdg_dialog_v1_unset_modal(w->dialog);
  return 1;
}
