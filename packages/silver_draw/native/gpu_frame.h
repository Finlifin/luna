#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <wayland-client.h>
typedef struct {
  uint32_t x, y, w, h, color;
} AtlasRegion;
_Static_assert(sizeof(AtlasRegion) == 20, "atlas region ABI");

typedef struct {
  const void *instances, *mask, *color;
  uint32_t count, width, height, mask_w, mask_h, color_w, color_h;
  float clear[4];
  uint32_t generation, entries, layer_count;
  const void *layers;
  uint64_t commit;
  uint64_t atlas_id;
  const AtlasRegion *regions;
} GpuFrame;
_Static_assert(offsetof(GpuFrame, atlas_id) == 96, "legacy frame prefix");
_Static_assert(sizeof(GpuFrame) == 112, "GPU frame ABI");

static inline bool glass_at(const GpuFrame *frame, uint32_t i) {
  uint32_t flags;
  memcpy(&flags, (const char *)frame->instances + 144ull * i + 132,
         sizeof flags);
  return (flags & 64u) != 0;
}

// Optional hardware module. The caller owns the window and frame spans.
typedef struct {
  void *(*open)(struct wl_display *, struct wl_surface *);
  bool (*draw)(void *, const GpuFrame *);
  bool (*present)(void *);
  void (*close)(void *);
} SilverWebGPU;

// Each consumer advances only after copying both planes. An arena might be
// older than its flight slot, or several commits ahead of it.
typedef struct {
  uint64_t id;
  uint32_t generation, entries;
  uint32_t mask_w, mask_h, color_w, color_h;
} AtlasCursor;

static inline bool atlas_continues(AtlasCursor c, const GpuFrame *f) {
  return f->atlas_id && c.id == f->atlas_id && c.generation == f->generation &&
         c.mask_w == f->mask_w && c.mask_h == f->mask_h &&
         c.color_w == f->color_w && c.color_h == f->color_h &&
         c.entries <= f->entries && (!f->entries || f->regions);
}

static inline AtlasCursor atlas_cursor(const GpuFrame *f) {
  return (AtlasCursor){f->atlas_id, f->generation, f->entries, f->mask_w,
                       f->mask_h,   f->color_w,    f->color_h};
}

typedef struct {
  size_t offset, stride, bytes, rows;
  unsigned binding;
  const uint8_t *src;
} AtlasPatch;

static inline bool atlas_patch(const GpuFrame *f, AtlasRegion r,
                               AtlasPatch *p) {
  uint32_t w = r.color ? f->color_w : f->mask_w;
  uint32_t h = r.color ? f->color_h : f->mask_h;
  size_t channels = r.color ? 4 : 1;
  if (r.x > w || r.w > w - r.x || r.y > h || r.h > h - r.y ||
      (uint64_t)w * h > SIZE_MAX / channels)
    return false;
  p->binding = r.color ? 2 : 1;
  p->src = r.color ? f->color : f->mask;
  p->stride = w * channels;
  p->offset = r.y * p->stride + r.x * channels;
  p->bytes = r.w * channels;
  p->rows = r.h;
  return p->src != NULL;
}
