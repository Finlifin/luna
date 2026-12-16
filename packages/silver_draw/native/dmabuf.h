#ifndef SILVER_DMABUF_H
#define SILVER_DMABUF_H
#include <stdint.h>
// Linux DMA-BUF producer ABI. Both planes are borrowed from lease. The
// producer completes its writes before publication and cannot recycle the
// surface until release. Pitch and offset are in bytes, including padding.
typedef struct {
  int fd;
  uint32_t pitch, offset;
  uint64_t modifier;
} SilverPlane;
typedef struct {
  SilverPlane planes[2];
  uint32_t width, height, visible_w, visible_h;
  uint32_t bits, full_range, bt709;
  float aspect;
  uint64_t serial;
  void *lease;
  void (*release)(void *);
} SilverDmaFrame;
typedef struct {
  void *context;
  // 1 = new retained frame, 0 = unchanged/not ready, -1 = failed.
  int (*acquire)(void *, uint64_t previous, SilverDmaFrame *);
} SilverDmaSource;
#endif
