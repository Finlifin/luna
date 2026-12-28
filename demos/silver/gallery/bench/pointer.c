// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#include <time.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <wayland-client.h>
static struct wl_proxy *mgr;
static const struct wl_message req[] = {{"motion", "uff", NULL},
                                        {"motion_absolute", "uuuuu", NULL},
                                        {"button", "uuu", NULL},
                                        {"axis", "uuf", NULL},
                                        {"frame", "", NULL}};
static const struct wl_interface ptr = {
    "zwlr_virtual_pointer_v1", 1, 5, req, 0, NULL};
static const struct wl_interface *types[] = {&wl_seat_interface, &ptr};
static const struct wl_message create[] = {
    {"create_virtual_pointer", "?on", types}};
static const struct wl_interface manager = {
    "zwlr_virtual_pointer_manager_v1", 1, 1, create, 0, NULL};
static void add(void *ctx, struct wl_registry *r, uint32_t name, const char *s,
                uint32_t v) {
  if (!strcmp(s, manager.name))
    mgr = wl_registry_bind(r, name, &manager, 1);
}
static void del(void *ctx, struct wl_registry *r, uint32_t name) {}
int main() {
  if (getenv("DISPLAY") || !getenv("XDG_RUNTIME_DIR") ||
      !strstr(getenv("XDG_RUNTIME_DIR"), "silver-gallery-"))
    return 1;
  struct wl_display *d = wl_display_connect(NULL);
  assert(d);
  struct wl_registry *r = wl_display_get_registry(d);
  static const struct wl_registry_listener l = {add, del};
  wl_registry_add_listener(r, &l, NULL);
  wl_display_roundtrip(d);
  assert(mgr);
  struct wl_proxy *p = wl_proxy_marshal_constructor(mgr, 0, &ptr, NULL, NULL);
  wl_display_roundtrip(d);
  usleep(300000);
  int x, y, b, t = 1000;
  while (scanf("%d%d%d", &x, &y, &b) == 3) {
    if (b == -2) {
      usleep(800000);
      continue;
    }
    wl_proxy_marshal(p, 1, t++, x, y, 1200, 800);
    wl_proxy_marshal(p, 4);
    wl_display_roundtrip(d);
    usleep(15000);
    if (b >= 0) {
      if (!b) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        printf("%lld\n", (long long)now.tv_sec * 1000000000 + now.tv_nsec);
      }
      wl_proxy_marshal(p, 2, t++, 272, b);
      wl_proxy_marshal(p, 4);
      wl_display_roundtrip(d);
      usleep(75000);
    }
  }
}
