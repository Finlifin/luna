// FFmpeg owns the decoder pool. An exported surface stays referenced by the
// latest frame and every Vulkan flight sampling it. No CPU video mapping.
#define _GNU_SOURCE
#include "dmabuf.h"
#include <errno.h>
#include <fcntl.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/hwcontext_vaapi.h>
#include <libavutil/time.h>
#include <libswresample/swresample.h>
#include <pthread.h>
#include <pulse/simple.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>
#include <va/va_drmcommon.h>

typedef struct {
  AVFrame *frame;
  VADRMPRIMESurfaceDescriptor drm;
  atomic_int refs;
  SilverDmaFrame desc;
} Lease;
typedef struct {
  AVFormatContext *format;
  AVCodecContext *codec;
  int stream;
  int64_t start;
} Track;
typedef struct {
  SilverDmaSource source;
  Track video, audio;
  AVBufferRef *hw;
  VADisplay display;
  Lease *latest;
  int wake_fd;
  pthread_mutex_t lock;
  pthread_t worker, sound;
  bool started, has_sound, paused, eof, stop, failed, muted, seeking;
  uint64_t epoch, serial;
  int64_t duration, base, origin, target;
} Player;

// The window may close before the worker joins. Retain the eventfd, never
// the window pointer. The counter is only a hint, not a count of frames.
static void notify_locked(Player *p) {
  if (p->wake_fd < 0)
    return;
  uint64_t one = 1;
  while (write(p->wake_fd, &one, sizeof one) < 0 && errno == EINTR) {
  }
}

static int state_locked(Player *p) {
  return p->failed ? -1 : p->eof ? 2 : p->paused ? 1 : 0;
}

int player_pending(Player *p, uint64_t serial, int state) {
  pthread_mutex_lock(&p->lock);
  int pending = serial != p->serial || state != state_locked(p);
  pthread_mutex_unlock(&p->lock);
  return pending;
}

int player_subscribe(Player *p, int wake_fd) {
  int fd = fcntl(wake_fd, F_DUPFD_CLOEXEC, 0);
  if (fd < 0)
    return 0;
  pthread_mutex_lock(&p->lock);
  if (p->wake_fd >= 0)
    close(p->wake_fd);
  p->wake_fd = fd;
  if (p->serial || p->failed)
    notify_locked(p);
  pthread_mutex_unlock(&p->lock);
  return 1;
}

static void release(void *ptr) {
  Lease *l = ptr;
  if (!l || atomic_fetch_sub(&l->refs, 1) != 1)
    return;
  for (uint32_t j = 0; j < l->drm.num_objects; j++)
    close(l->drm.objects[j].fd);
  av_frame_free(&l->frame);
  free(l);
}
static int acquire(void *ctx, uint64_t last, SilverDmaFrame *out) {
  Player *p = ctx;
  pthread_mutex_lock(&p->lock);
  Lease *l = p->latest;
  int result = p->failed ? -1 : 0;
  if (!result && l && last != l->desc.serial) {
    atomic_fetch_add(&l->refs, 1);
    *out = l->desc;
    result = 1;
  }
  pthread_mutex_unlock(&p->lock);
  return result;
}
static Lease *export_frame(Player *p, AVFrame *frame) {
  if (frame->format != AV_PIX_FMT_VAAPI)
    return NULL;
  VASurfaceID surface = (uintptr_t)frame->data[3];
  if (vaSyncSurface(p->display, surface) != VA_STATUS_SUCCESS)
    return NULL;
  Lease *l = calloc(1, sizeof(*l));
  if (!l)
    return NULL;
  atomic_init(&l->refs, 1);
  VADRMPRIMESurfaceDescriptor *d = &l->drm;
  if (vaExportSurfaceHandle(
          p->display, surface, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
          VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
          d) != VA_STATUS_SUCCESS) {
    free(l);
    return NULL;
  }
  if ((d->fourcc != VA_FOURCC_NV12 && d->fourcc != VA_FOURCC_P010) ||
      d->num_layers != 2)
    goto bad;
  if (!(l->frame = av_frame_clone(frame)))
    goto bad;
  AVRational sar = av_guess_sample_aspect_ratio(
      p->video.format, p->video.format->streams[p->video.stream], frame);
  double aspect = (double)frame->width / frame->height;
  if (sar.num > 0 && sar.den > 0)
    aspect *= av_q2d(sar);
  l->desc =
      (SilverDmaFrame){.width = d->width,
                       .height = d->height,
                       .visible_w = frame->width,
                       .visible_h = frame->height,
                       .bits = d->fourcc == VA_FOURCC_P010 ? 10 : 8,
                       .aspect = aspect,
                       .full_range = frame->color_range == AVCOL_RANGE_JPEG,
                       .bt709 = frame->colorspace == AVCOL_SPC_BT709 ||
                                (frame->colorspace == AVCOL_SPC_UNSPECIFIED &&
                                 frame->height >= 720),
                       .lease = l,
                       .release = release};
  for (int i = 0; i < 2; i++) {
    unsigned obj = d->layers[i].object_index[0];
    if (d->layers[i].num_planes != 1 || obj >= d->num_objects)
      goto bad;
    l->desc.planes[i] = (SilverPlane){d->objects[obj].fd, d->layers[i].pitch[0],
                                      d->layers[i].offset[0],
                                      d->objects[obj].drm_format_modifier};
  }
  return l;
bad:
  release(l);
  return NULL;
}
static enum AVPixelFormat choose_va(AVCodecContext *c,
                                    const enum AVPixelFormat *choices) {
  for (; *choices != AV_PIX_FMT_NONE; choices++)
    if (*choices == AV_PIX_FMT_VAAPI)
      return *choices;
  return AV_PIX_FMT_NONE;
}
static bool open_track(Track *t, const char *path, AVBufferRef *device) {
  const AVCodec *codec = NULL;
  if (avformat_open_input(&t->format, path, NULL, NULL) < 0 ||
      avformat_find_stream_info(t->format, NULL) < 0)
    return false;
  t->stream = av_find_best_stream(
      t->format, device ? AVMEDIA_TYPE_VIDEO : AVMEDIA_TYPE_AUDIO, -1, -1,
      &codec, 0);
  if (t->stream < 0)
    return false;
  AVStream *s = t->format->streams[t->stream];
  t->start =
      t->format->start_time == AV_NOPTS_VALUE ? 0 : t->format->start_time;
  t->codec = avcodec_alloc_context3(codec);
  if (!t->codec || avcodec_parameters_to_context(t->codec, s->codecpar) < 0)
    return false;
  t->codec->pkt_timebase = s->time_base;
  if (device) {
    t->codec->hw_device_ctx = av_buffer_ref(device);
    if (!t->codec->hw_device_ctx)
      return false;
    t->codec->get_format = choose_va;
    t->codec->extra_hw_frames = 6;
    t->codec->thread_count = 1;
  }
  return avcodec_open2(t->codec, codec, NULL) >= 0;
}
static int decode(Track *t, AVPacket *pkt, AVFrame *f) {
  for (;;) {
    int r = avcodec_receive_frame(t->codec, f);
    if (r != AVERROR(EAGAIN))
      return r;
    do {
      av_packet_unref(pkt);
      r = av_read_frame(t->format, pkt);
    } while (r >= 0 && pkt->stream_index != t->stream);
    if (r < 0 && r != AVERROR_EOF)
      return r;
    r = avcodec_send_packet(t->codec, r < 0 ? NULL : pkt);
    av_packet_unref(pkt);
    if (r < 0)
      return r;
  }
}
static int64_t now(Player *p) {
  int64_t pos = p->base + (p->paused ? 0 : av_gettime_relative() - p->origin);
  return p->duration > 0 && pos > p->duration ? p->duration : pos;
}
static int64_t pts(Track *t, AVFrame *f, int64_t fallback) {
  if (f->best_effort_timestamp == AV_NOPTS_VALUE)
    return fallback;
  return av_rescale_q(f->best_effort_timestamp,
                      t->format->streams[t->stream]->time_base,
                      AV_TIME_BASE_Q) -
         t->start;
}
static bool seek_track(Track *t, int64_t target) {
  if (av_seek_frame(t->format, -1, target + t->start, AVSEEK_FLAG_BACKWARD) < 0)
    return false;
  avcodec_flush_buffers(t->codec);
  return true;
}
static void *video_main(void *ctx) {
  Player *p = ctx;
  Track *t = &p->video;
  AVFrame *f = av_frame_alloc();
  AVPacket *pkt = av_packet_alloc();
  uint64_t epoch = 0;
  int64_t floor = 0, next = 0;
  bool preview = true;
  if (!f || !pkt)
    goto fail;
  for (;;) {
    pthread_mutex_lock(&p->lock);
    bool quit = p->stop, idle = p->paused;
    bool changed = epoch != p->epoch;
    if (changed) {
      epoch = p->epoch;
      floor = next = p->target;
    }
    pthread_mutex_unlock(&p->lock);
    if (quit)
      break;
    if (changed) {
      if (!seek_track(t, floor))
        goto fail;
      preview = true;
    }
    if (idle && !preview) {
      av_usleep(10000);
      continue;
    }
    int r = decode(t, pkt, f);
    if (r == AVERROR_EOF) {
      pthread_mutex_lock(&p->lock);
      if (epoch == p->epoch) {
        if (!p->latest) {
          pthread_mutex_unlock(&p->lock);
          goto fail;
        }
        p->base = p->duration ? p->duration : now(p);
        p->seeking = false;
        p->paused = p->eof = true;
        notify_locked(p);
      }
      pthread_mutex_unlock(&p->lock);
      preview = false;
      continue;
    }
    if (r < 0)
      goto fail;
    int64_t at = pts(t, f, next);
    next = at + (f->duration > 0
                     ? av_rescale_q(f->duration, t->codec->pkt_timebase,
                                    AV_TIME_BASE_Q)
                     : 33333);
    if (next <= floor)
      continue;
    for (;;) {
      pthread_mutex_lock(&p->lock);
      bool stale = p->stop || epoch != p->epoch;
      int64_t delay = at - now(p);
      bool wait = p->paused && !preview;
      pthread_mutex_unlock(&p->lock);
      if (stale || (!preview && delay < -80000))
        break;
      if (!preview && (wait || delay > 0)) {
        av_usleep(wait || delay > 5000 ? 5000 : delay);
        continue;
      }
      Lease *l = export_frame(p, f);
      if (!l)
        goto fail;
      pthread_mutex_lock(&p->lock);
      if (epoch == p->epoch && (!p->paused || preview)) {
        if (!p->serial && !epoch)
          p->origin = av_gettime_relative();
        p->seeking = false;
        l->desc.serial = ++p->serial;
        Lease *old = p->latest;
        p->latest = l;
        notify_locked(p);
        l = old;
        preview = false;
      }
      pthread_mutex_unlock(&p->lock);
      release(l);
      break;
    }
  }
  goto done;
fail:
  fprintf(stderr, "Player: VA-API decode or DRM PRIME export failed (NV12 / "
                  "P010 required)\n");
  pthread_mutex_lock(&p->lock);
  p->failed = true;
  notify_locked(p);
  pthread_mutex_unlock(&p->lock);
done:
  av_packet_free(&pkt);
  av_frame_free(&f);
  return NULL;
}
// Keep blocking sound-server writes and audio preroll off both UI and video.
// A seek or pause discards buffered samples and reanchors to the video clock.
static void *audio_main(void *ctx) {
  Player *p = ctx;
  Track *t = &p->audio;
  AVFrame *f = av_frame_alloc();
  AVPacket *pkt = av_packet_alloc();
  SwrContext *swr = NULL;
  uint8_t *buf = NULL;
  AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
  pa_sample_spec spec = {PA_SAMPLE_S16LE, 48000, 2};
  pa_buffer_attr attr = {.maxlength = 32768,
                         .tlength = 11520,
                         .prebuf = 0,
                         .minreq = (uint32_t)-1,
                         .fragsize = (uint32_t)-1};
  pa_simple *out = pa_simple_new(NULL, "Silver", PA_STREAM_PLAYBACK, NULL,
                                 "Player", &spec, NULL, &attr, NULL);
  if (!out || !f || !pkt)
    goto done;
  uint64_t epoch = 0;
  bool idle = false, drained = false;
  int64_t next = 0;
  for (;;) {
    pthread_mutex_lock(&p->lock);
    bool quit = p->stop || p->failed, off = p->paused || p->muted || !p->latest;
    int64_t clock = now(p);
    bool changed = epoch != p->epoch;
    epoch = p->epoch;
    pthread_mutex_unlock(&p->lock);
    if (quit)
      break;
    if (off) {
      if (!idle)
        pa_simple_flush(out, NULL);
      idle = true;
      av_usleep(10000);
      continue;
    }
    if (idle || changed) {
      pa_simple_flush(out, NULL);
      if (!seek_track(t, clock))
        break;
      swr_free(&swr);
      next = clock;
      idle = drained = false;
    }
    if (drained) {
      av_usleep(10000);
      continue;
    }
    int r = decode(t, pkt, f);
    if (r == AVERROR_EOF) {
      drained = true;
      continue;
    }
    if (r < 0)
      break;
    int64_t at = pts(t, f, next);
    next = at + av_rescale(f->nb_samples, 1000000, f->sample_rate);
    if (next < clock - 20000)
      continue;
    if (!swr && (swr_alloc_set_opts2(&swr, &stereo, AV_SAMPLE_FMT_S16, 48000,
                                     &f->ch_layout, f->format, f->sample_rate,
                                     0, NULL) < 0 ||
                 swr_init(swr) < 0))
      break;
    int n = swr_get_out_samples(swr, f->nb_samples);
    if (n < 0 || n > 480000 || av_reallocp(&buf, (size_t)n * 4) < 0)
      break;
    n = swr_convert(swr, &buf, n, (const uint8_t **)f->extended_data,
                    f->nb_samples);
    if (n < 0)
      break;
    bool skip = false;
    for (;;) {
      pthread_mutex_lock(&p->lock);
      skip = p->stop || epoch != p->epoch || p->paused || p->muted;
      int64_t delta = at - now(p);
      pthread_mutex_unlock(&p->lock);
      if (skip || delta < 65000)
        break;
      av_usleep(5000);
    }
    if (!skip && n && pa_simple_write(out, buf, n * 4, NULL) < 0)
      break;
  }
done:
  if (out)
    pa_simple_free(out);
  av_free(buf);
  swr_free(&swr);
  av_frame_free(&f);
  av_packet_free(&pkt);
  pthread_mutex_lock(&p->lock);
  if (!p->stop)
    fprintf(stderr, "Player: audio unavailable\n");
  pthread_mutex_unlock(&p->lock);
  return NULL;
}
static void close_track(Track *t) {
  avcodec_free_context(&t->codec);
  avformat_close_input(&t->format);
}
void player_close(Player *p) {
  if (!p)
    return;
  pthread_mutex_lock(&p->lock);
  p->stop = true;
  pthread_mutex_unlock(&p->lock);
  if (p->started)
    pthread_join(p->worker, NULL);
  if (p->has_sound)
    pthread_join(p->sound, NULL);
  release(p->latest);
  close_track(&p->video);
  close_track(&p->audio);
  av_buffer_unref(&p->hw);
  if (p->wake_fd >= 0)
    close(p->wake_fd);
  pthread_mutex_destroy(&p->lock);
  free(p);
}
Player *player_open(const char *path) {
  struct stat st;
  if (stat(path, &st) || !S_ISREG(st.st_mode))
    return NULL;
  Player *p = calloc(1, sizeof(*p));
  if (!p)
    return NULL;
  if (pthread_mutex_init(&p->lock, NULL)) {
    free(p);
    return NULL;
  }
  p->wake_fd = -1;
  p->source = (SilverDmaSource){p, acquire};
  if (av_hwdevice_ctx_create(&p->hw, AV_HWDEVICE_TYPE_VAAPI,
                             getenv("SILVER_VA_DEVICE"), NULL, 0) < 0 ||
      !open_track(&p->video, path, p->hw))
    goto bad;
  AVHWDeviceContext *hw = (AVHWDeviceContext *)p->hw->data;
  p->display = ((AVVAAPIDeviceContext *)hw->hwctx)->display;
  p->duration = p->video.format->duration > 0 ? p->video.format->duration : 0;
  bool audio = av_find_best_stream(p->video.format, AVMEDIA_TYPE_AUDIO, -1, -1,
                                   NULL, 0) >= 0 &&
               open_track(&p->audio, path, NULL);
  p->origin = av_gettime_relative();
  if (pthread_create(&p->worker, NULL, video_main, p))
    goto bad;
  p->started = true;
  if (audio && !pthread_create(&p->sound, NULL, audio_main, p))
    p->has_sound = true;
  return p;
bad:
  player_close(p);
  return NULL;
}
SilverDmaSource *player_source(Player *p) { return &p->source; }
uint64_t player_length(Player *p) { return p->duration / 1000; }
uint64_t player_position(Player *p) {
  pthread_mutex_lock(&p->lock);
  int64_t pos = now(p);
  pthread_mutex_unlock(&p->lock);
  return pos / 1000;
}
uint64_t player_serial(Player *p) {
  pthread_mutex_lock(&p->lock);
  uint64_t n = p->serial;
  pthread_mutex_unlock(&p->lock);
  return n;
}
int player_state(Player *p) {
  pthread_mutex_lock(&p->lock);
  int s = state_locked(p);
  pthread_mutex_unlock(&p->lock);
  return s;
}
int player_waiting(Player *p) {
  pthread_mutex_lock(&p->lock);
  bool waiting = !p->failed && (!p->latest || p->seeking);
  pthread_mutex_unlock(&p->lock);
  return waiting;
}
static void jump(Player *p, int64_t target) {
  if (p->duration > 0 && target >= p->duration)
    target = p->duration - 1;
  p->target = p->base = target > 0 ? target : 0;
  p->origin = av_gettime_relative();
  p->seeking = true;
  p->epoch++;
  p->eof = false;
}
void player_seek(Player *p, uint64_t ms) {
  pthread_mutex_lock(&p->lock);
  if (ms <= INT64_MAX / 1000)
    jump(p, ms * 1000);
  pthread_mutex_unlock(&p->lock);
}
void player_toggle(Player *p) {
  pthread_mutex_lock(&p->lock);
  if (p->eof)
    jump(p, 0);
  p->base = now(p);
  p->origin = av_gettime_relative();
  p->paused = !p->paused;
  pthread_mutex_unlock(&p->lock);
}
void player_mute(Player *p, int mute) {
  pthread_mutex_lock(&p->lock);
  p->muted = mute;
  pthread_mutex_unlock(&p->lock);
}
