#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <wayland-client.h>
typedef struct {
  const void *instances, *mask, *color;
  uint32_t count, width, height, mask_w, mask_h, color_w, color_h;
  float clear[4];
  uint32_t generation, entries, layer_count;
  const void *layers;
  uint64_t commit;
} GpuFrame;
_Static_assert(sizeof(GpuFrame) == 96, "GPU frame ABI");

// Optional hardware module. The caller owns the window and frame spans.
typedef struct {
  void *(*open)(struct wl_display *, struct wl_surface *);
  bool (*draw)(void *, const GpuFrame *);
  bool (*present)(void *);
  void (*close)(void *);
} SilverWebGPU;
