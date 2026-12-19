// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "platform.h"

#include "outlines.h"

#include "shaders.h"
#ifdef _WIN32
#include <GL/glcorearb.h>

#include "load.h"
#else
#define GL_GLEXT_PROTOTYPES
#include <GL/glcorearb.h>
static bool load_gl(void) { return true; }
#endif

typedef struct {
  uint32_t code, fg, bg, flags, mark;
} Cell;
typedef struct {
  uint32_t slots, fg, bg, flags;
} Item;
typedef struct {
  uint32_t first, end, slot, pad;
} Job;
typedef struct {
  uint32_t key, stamp;
} Tile;
enum { CAP = 4096, MAX_JOBS = 128 };
typedef struct {
  Platform window;
  Fonts fonts;
  Path path;
  Tile slots[CAP];
  uint32_t epoch, dispatched;
  Job jobs[MAX_JOBS];
  size_t queued;
  int tile;
  GLuint compute, draw, vao, buffers[3], texture;
  Item *items;
  size_t count;
  bool ready;
  uint8_t *masks;
  uint32_t *pixels;
  size_t capacity;
} Grid;
_Static_assert(sizeof(Cell) == 20 && sizeof(Item) == 16 && sizeof(Edge) == 16,
               "grid ABI");

#include "software.h"

static bool attach(GLuint program, GLenum type, const char *source) {
  GLuint shader = glCreateShader(type);
  glShaderSource(shader, 1, &source, NULL);
  glCompileShader(shader);
  GLint ok = 0;
  glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
  if (ok)
    glAttachShader(program, shader);
  else {
    char msg[2048];
    glGetShaderInfoLog(shader, sizeof(msg), NULL, msg);
    fprintf(stderr, "grid shader: %s\n", msg);
  }
  glDeleteShader(shader);
  return ok;
}
static bool link_program(GLuint program) {
  glLinkProgram(program);
  GLint ok = 0;
  glGetProgramiv(program, GL_LINK_STATUS, &ok);
  if (!ok) {
    char msg[2048];
    glGetProgramInfoLog(program, sizeof(msg), NULL, msg);
    fprintf(stderr, "grid program: %s\n", msg);
  }
  return ok;
}
static bool init(Grid *g, int tile) {
  if (tile == g->tile)
    return true;
  fonts_close(&g->fonts, &g->window);
  memset(&g->fonts, 0, sizeof(g->fonts));
  if (!fonts_init(&g->fonts, &g->window, tile))
    return false;
  memset(g->slots, 0, sizeof(g->slots));
  if (!g->ready) {
    free(g->masks);
    g->masks = calloc(CAP, tile * tile);
    g->tile = g->masks ? tile : 0;
    return g->masks != NULL;
  }
  g->tile = tile;
  glDeleteTextures(1, &g->texture);
  glGenTextures(1, &g->texture);
  glBindTexture(GL_TEXTURE_2D, g->texture);
  glTexStorage2D(GL_TEXTURE_2D, 1, GL_R8, tile * 64, tile * 64);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  glBindImageTexture(0, g->texture, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_R8);
  return glGetError() == GL_NO_ERROR;
}
API void sg_close(Grid *g) {
  if (!g)
    return;
  if (g->ready) {
    glDeleteTextures(1, &g->texture);
    glDeleteBuffers(3, g->buffers);
    glDeleteVertexArrays(1, &g->vao);
    if (g->compute)
      glDeleteProgram(g->compute);
    if (g->draw)
      glDeleteProgram(g->draw);
  }
  fonts_close(&g->fonts, &g->window);
  platform_close(&g->window);
  free(g->pixels);
  free(g->masks);
  free(g->items);
  free(g->path.edges);
  free(g);
}
static Grid *open_backend(const char *title, int decorated, bool cpu) {
  Grid *g = calloc(1, sizeof(Grid));
  if (!g)
    return NULL;
  if (!platform_open(&g->window, title, decorated != 0, cpu))
    goto fail;
  if (cpu) {
    fprintf(stderr, "Silver Grid: CPU rasterizer\n");
    platform_show(&g->window);
    return g;
  }
  if (!load_gl())
    goto fail;
  g->ready = true;
  const char *renderer = (const char *)glGetString(GL_RENDERER);
  if (!renderer)
    goto fail;
  fprintf(stderr, "Silver Grid: %s / %s\n", renderer, glGetString(GL_VERSION));
  if (strstr(renderer, "llvmpipe") || strstr(renderer, "softpipe") ||
      strstr(renderer, "Software Rasterizer") ||
      strstr(renderer, "GDI Generic"))
    goto fail;
  g->compute = glCreateProgram();
  g->draw = glCreateProgram();
  if (!attach(g->compute, GL_COMPUTE_SHADER, mask_comp) ||
      !link_program(g->compute) ||
      !attach(g->draw, GL_VERTEX_SHADER, grid_vert) ||
      !attach(g->draw, GL_FRAGMENT_SHADER, grid_frag) || !link_program(g->draw))
    goto fail;
  glGenBuffers(3, g->buffers);
  glGenVertexArrays(1, &g->vao);
  glBindVertexArray(g->vao);
  if (glGetError() != GL_NO_ERROR)
    goto fail;
  platform_show(&g->window);
  return g;
fail:
  sg_close(g);
  return NULL;
}
API Grid *sg_open_mode(const char *title, int decorated) {
  const char *mode = getenv("SILVER_GRID_BACKEND");
  if (mode && !strcmp(mode, "cpu"))
    return open_backend(title, decorated, true);
  Grid *g = open_backend(title, decorated, false);
  if (g || (mode && !strcmp(mode, "gpu")))
    return g;
  // A failed WGL setup may already have fixed the DC pixel format.
  // Reopen with a fresh native target suitable for software presentation.
  return open_backend(title, decorated, true);
}
API int sg_ready(Grid *g) { return platform_ready(&g->window); }
API int sg_is_gpu(Grid *g) { return g->ready; }
static void upload(Grid *g, int index, const void *data, size_t n) {
  glBindBuffer(GL_SHADER_STORAGE_BUFFER, g->buffers[index]);
  glBufferData(GL_SHADER_STORAGE_BUFFER, n, data, GL_STREAM_DRAW);
  glBindBufferBase(GL_SHADER_STORAGE_BUFFER, index, g->buffers[index]);
}
static void dispatch_jobs(Grid *g) {
  if (!g->queued)
    return;
  if (!g->ready) {
    for (size_t i = 0; i < g->queued; ++i)
      cpu_mask(g, g->jobs[i]);
  } else {
    upload(g, 1, g->path.edges, g->path.count * sizeof(Edge));
    upload(g, 2, g->jobs, g->queued * sizeof(Job));
    glUseProgram(g->compute);
    glUniform1i(0, g->tile);
    int groups = (g->tile + 7) / 8;
    glDispatchCompute(groups, groups, g->queued);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT |
                    GL_SHADER_IMAGE_ACCESS_BARRIER_BIT);
  }
  g->dispatched += g->queued;
  g->queued = 0;
  g->path.count = 0;
}
static unsigned glyph(Grid *g, uint32_t cp, bool wide, bool mark) {
  if (!cp || cp == 32 || cp == 9 || cp == 0xfe0f)
    return 0;
  uint32_t key = cp | (wide ? 1u << 24 : 0) | (mark ? 1u << 25 : 0);
  // Probe the hashed home slot first. No slot referenced by this frame
  // can be overwritten until the entire instance list has been submitted.
  unsigned home = (key * 2654435761u) >> 20;
  unsigned first = 0;
  for (unsigned n = 0; n < CAP; n++) {
    unsigned i = (home + n) % CAP;
    if (!i)
      continue;
    Tile *slot = &g->slots[i];
    if (slot->key == key) {
      slot->stamp = g->epoch;
      return i;
    }
    if (!first && slot->stamp != g->epoch)
      first = i;
    if (!slot->key) {
      first = i;
      break;
    }
  }
  if (!first)
    return 0;
  Path *path = &g->path;
  path->first = path->count;
  int width = wide ? g->tile : g->tile / 2;
  if (!outline(&g->fonts, &g->window, path, cp, width, g->tile, mark) ||
      path->count == path->first) {
    path->count = path->first;
    if (mark || cp == 0x3000 || cp == 0xa0)
      return 0;
    if (cp != 0xfffd)
      return glyph(g, 0xfffd, wide, false);
    return 0;
  }
  if (path->failed)
    return 0;
  g->slots[first] = (Tile){key, g->epoch};
  g->jobs[g->queued++] = (Job){path->first, path->count, first, 0};
  if (g->queued == MAX_JOBS || path->count > 65536)
    dispatch_jobs(g);
  return first;
}

API Grid *sg_open(const char *title) { return sg_open_mode(title, 1); }
API int sg_size(Grid *g, int axis) {
  Platform *p = &g->window;
  if (axis == 0)
    return p->width;
  if (axis == 1)
    return p->height;
  return (p->scale + 6) / 12;
}
API int sg_poll(Grid *g, Input *event) { return next_event(&g->window, event); }
API void sg_wait(Grid *g, int ms) { platform_wait(&g->window, ms); }
API int sg_copy(Grid *g, const char *s) { return copy_text(&g->window, s); }
API const char *sg_paste(Grid *g) { return paste_text(&g->window); }
API int sg_frame(Grid *g, const Cell *cells, int cols, int rows, int width,
                 int verify) {
  if (cols <= 0 || rows <= 0 || width < 4 || width > 64 ||
      (int64_t)cols * rows > 2000000)
    return 0;
  if (!init(g, width * 2))
    return 0;
  size_t count = (size_t)cols * rows;
  bool resized = count != g->count;
  if (resized) {
    Item *items = realloc(g->items, count * sizeof(Item));
    if (!items)
      return 0;
    g->items = items;
    g->count = count;
  }
  if (!++g->epoch) {
    memset(g->slots, 0, sizeof(g->slots));
    g->epoch = 1;
  }
  size_t first = count, end = 0;
  for (size_t i = 0; i < count; i++) {
    Cell c = cells[i];
    bool wide = (c.flags & 16) != 0;
    unsigned base = glyph(g, c.code, wide, false),
             accent = glyph(g, c.mark, wide, true);
    Item item = {base | (accent << 16), c.fg, c.bg, c.flags};
    if (resized || memcmp(g->items + i, &item, sizeof(Item))) {
      if (first > i)
        first = i;
      end = i + 1;
      g->items[i] = item;
    }
  }
  if (g->path.failed)
    return 0;
  dispatch_jobs(g);
  if (!g->ready)
    return cpu_frame(g, cols, rows, verify);
  if (resized)
    upload(g, 0, g->items, count * sizeof(Item));
  else if (first < end) {
    glBindBuffer(GL_SHADER_STORAGE_BUFFER, g->buffers[0]);
    glBufferSubData(GL_SHADER_STORAGE_BUFFER, first * sizeof(Item),
                    (end - first) * sizeof(Item), g->items + first);
  }
  int w = g->window.width, h = g->window.height;
  glViewport(0, 0, w, h);
  glClearColor(.055f, .067f, .09f, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glUseProgram(g->draw);
  glUniform4i(0, w, h, cols, width);
  glDrawArraysInstanced(GL_TRIANGLES, 0, 6, (GLsizei)count);
  if (verify) {
    // Only tests read back pixels. The first cell is a white glyph on black.
    uint8_t pixels[128 * 64 * 4];
    int ink = 0, empty = 0, solid = 0;
    if (h < 2 * width || w < width)
      return 0;
    glReadPixels(0, h - 2 * width, width, 2 * width, GL_RGBA, GL_UNSIGNED_BYTE,
                 pixels);
    for (int i = 0; i < 2 * width * width; i++) {
      if (pixels[i * 4] >= 240)
        solid++;
      if (pixels[i * 4] > 96)
        ink++;
      if (pixels[i * 4] < 16)
        empty++;
    }
    fprintf(stderr, "GPU glyph: %d ink pixels, %d background, %u cached jobs\n",
            ink, empty, g->dispatched);
    fprintf(stderr, "Grid: %dx%d, scale %d/120, cell %dx%d, solid %d\n", w, h,
            g->window.scale, width, 2 * width, solid);
    if (!ink || !empty)
      return 0;
  }
  return glGetError() == GL_NO_ERROR && swap_frame(&g->window);
}
