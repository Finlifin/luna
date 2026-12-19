// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#include "common.h"
#include <gtk/gtk.h>
static PangoLayout *line(PangoContext *ctx, const Case &c,
                         PangoFontDescription *f) {
  auto l = pango_layout_new(ctx);
  pango_layout_set_font_description(l, f);
  pango_layout_set_text(l, c.text, -1);
  if (c.width)
    pango_layout_set_width(l, c.width * PANGO_SCALE);
  return l;
}
static void cpu(PangoFontDescription *f) {
  auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 1200, 800);
  auto cr = cairo_create(surface);
  auto ctx = pango_cairo_create_context(cr);
  pango_context_set_round_glyph_positions(ctx, FALSE);
  for (auto c : cases) {
    pango_font_description_set_family(
        f, strcmp(c.name, "cjk") == 0 ? "YRDZST" : "DejaVu Sans");
    for (int j = 0; j < 55; j++) {
      int total = 0;
      auto t = Clock::now();
      for (int i = 0; i < 256; i++) {
        auto l = line(ctx, c, f);
        int width;
        pango_layout_get_size(l, &width, nullptr);
        total += width / PANGO_SCALE + 1000 * pango_layout_get_line_count(l);
        g_object_unref(l);
      }
      report(c.name, ns(t), 256, total);
    }
  }
  std::array<PangoLayout *, 128> lines;
  for (auto &l : lines)
    l = line(ctx, cases[0], f);
  double dy = 18 - pango_layout_get_baseline(lines[0]) / double(PANGO_SCALE);
  for (int j = 0; j < 105; j++) {
    auto t = Clock::now();
    cairo_set_source_rgb(cr, 24. / 255, 28. / 255, 30. / 255);
    cairo_paint(cr);
    cairo_set_source_rgb(cr, 228. / 255, 229. / 255, 223. / 255);
    for (int i = 0; i < 128; i++) {
      cairo_move_to(cr, i % 4 * 300 + 12 + j % 32, i / 4 * 25 + dy);
      pango_cairo_show_layout(cr, lines[i]);
    }
    cairo_surface_flush(surface);
    auto elapsed = ns(t);
    report("raster", elapsed, 1, *cairo_image_surface_get_data(surface));
  }
  for (auto l : lines)
    g_object_unref(l);
  g_object_unref(ctx);
  cairo_destroy(cr);
  cairo_surface_destroy(surface);
}
struct Grid {
  GtkWidget parent;
  GskRenderNode *grid;
  int phase;
};
using GridClass = GtkWidgetClass;
G_DEFINE_TYPE(Grid, grid, GTK_TYPE_WIDGET)
static void grid_init(Grid *) {}
static void grid_class_init(GridClass *k) {
  k->snapshot = [](GtkWidget *widget, GtkSnapshot *snap) {
    auto g = (Grid *)widget;
    GdkRGBA canvas{24.f / 255, 28.f / 255, 30.f / 255, 1};
    graphene_rect_t rect = GRAPHENE_RECT_INIT(0, 0, 1200, 800);
    gtk_snapshot_append_color(snap, &canvas, &rect);
    graphene_point_t pos = GRAPHENE_POINT_INIT(float(offset(g->phase)), 0);
    gtk_snapshot_translate(snap, &pos);
    gtk_snapshot_append_node(snap, g->grid);
  };
}
static auto start = Clock::now();
static int frames;
static GMainLoop *loop;
int main(int argc, char **) {
  auto f = pango_font_description_from_string("DejaVu Sans 16px");
  if (argc == 1) {
    cpu(f);
    pango_font_description_free(f);
    return 0;
  }
  gtk_init();
  auto w = GTK_WINDOW(gtk_window_new());
  gtk_window_set_decorated(w, FALSE);
  gtk_window_set_default_size(w, 1200, 800);
  auto g = (Grid *)g_object_new(grid_get_type(), nullptr);
  gtk_window_set_child(w, GTK_WIDGET(g));
  auto ctx = gtk_widget_get_pango_context(GTK_WIDGET(g));
  auto l = line(ctx, cases[0], f);
  auto snap = gtk_snapshot_new();
  GdkRGBA ink{228.f / 255, 229.f / 255, 223.f / 255, 1};
  for (int i = 0; i < 128; i++) {
    gtk_snapshot_save(snap);
    graphene_point_t pos = GRAPHENE_POINT_INIT(
        float(i % 4 * 300 + 12),
        float(i / 4 * 25 + 18) -
            pango_layout_get_baseline(l) / float(PANGO_SCALE));
    gtk_snapshot_translate(snap, &pos);
    gtk_snapshot_append_layout(snap, l, &ink);
    gtk_snapshot_restore(snap);
  }
  g->grid = gtk_snapshot_free_to_node(snap);
  g_object_unref(l);
  pango_font_description_free(f);
  loop = g_main_loop_new(nullptr, FALSE);
  gtk_window_present(w);
  auto renderer = gtk_native_get_renderer(GTK_NATIVE(w));
  fprintf(stderr, "renderer %s\n", G_OBJECT_TYPE_NAME(renderer));
  auto clock = gtk_widget_get_frame_clock(GTK_WIDGET(w));
  g_signal_connect(clock, "after-paint",
                   G_CALLBACK(+[](GdkFrameClock *, gpointer) {
                     report("frame", ns(start), frames, 0);
                     if (++frames == 1200)
                       g_main_loop_quit(loop);
                   }),
                   nullptr);
  gtk_widget_add_tick_callback(
      GTK_WIDGET(g),
      +[](GtkWidget *widget, GdkFrameClock *, gpointer) -> gboolean {
        ((Grid *)widget)->phase++;
        gtk_widget_queue_draw(widget);
        return G_SOURCE_CONTINUE;
      },
      nullptr, nullptr);
  g_main_loop_run(loop);
  auto node = g->grid;
  gtk_window_destroy(w);
  gsk_render_node_unref(node);
  g_main_loop_unref(loop);
}
