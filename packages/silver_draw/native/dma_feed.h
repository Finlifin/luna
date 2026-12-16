#ifndef SILVER_DMA_FEED_H
#define SILVER_DMA_FEED_H
#include "dmabuf.h"
#include <errno.h>
#include <sys/eventfd.h>
#include <unistd.h>

// One producer, one window. Keep the feed alive through window destruction.
// The producer synchronizes acquire with publication and owns all leases.
typedef struct {
  SilverDmaSource source;
  int ready;
} SilverDmaFeed;

static inline int silver_feed_init(SilverDmaFeed *feed, SilverDmaSource source) {
  feed->source = source;
  feed->ready = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  return feed->ready >= 0;
}

static inline void silver_feed_publish(SilverDmaFeed *feed) {
  // A saturated counter already signals readiness.
  while (eventfd_write(feed->ready, 1) < 0 && errno == EINTR) {
  }
}

static inline int silver_feed_take(SilverDmaFeed *feed) {
  eventfd_t count;
  while (eventfd_read(feed->ready, &count) < 0) {
    if (errno != EINTR)
      return 0;
  }
  return 1;
}

static inline void silver_feed_drop(SilverDmaFeed *feed) {
  if (feed->ready >= 0)
    close(feed->ready);
  feed->ready = -1;
}
#endif
