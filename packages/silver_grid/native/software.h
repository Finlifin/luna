// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// Same signed horizontal coverage as mask.comp. Accumulate each crossing
// into two adjacent bins, then integrate the row from right to left.
static void cpu_mask(Grid *g, Job job) {
  const int n = g->tile;
  uint8_t *dest = g->masks + job.slot * n * n;
  for (int y = 0; y < n; ++y) {
    float coverage[128] = {0};
    for (int s = 0; s < 8; ++s) {
      float scan = y + (s + .5f) / 8.f, bins[129] = {0};
      for (unsigned j = job.first; j < job.end; ++j) {
        Edge e = g->path.edges[j];
        if ((scan < e.a.y) == (scan < e.b.y))
          continue;
        float x = e.a.x + (scan - e.a.y) * (e.b.x - e.a.x) / (e.b.y - e.a.y);
        if (!(x > 0))
          continue;
        float sign = e.a.y < e.b.y ? 1.f : -1.f;
        if (x >= n)
          bins[n] += sign;
        else {
          int k = (int)x;
          bins[k + 1] += sign * (x - k);
          bins[k] += sign * (1 - (x - k));
        }
      }
      float sum = 0;
      for (int x = n - 1; x >= 0; --x) {
        sum += bins[x + 1];
        coverage[x] += fminf(1.f, fabsf(sum));
      }
    }
    for (int x = 0; x < n; ++x)
      *dest++ = (uint8_t)(coverage[x] * (255.f / 8.f) + .5f);
  }
}

static uint32_t cpu_mix(uint32_t bg, uint32_t fg, unsigned a) {
  if (!a)
    return bg;
  if (a == 255)
    return fg;
  unsigned b = 255 - a, out = 0;
  for (int shift = 0; shift < 24; shift += 8)
    out |= ((((bg >> shift) & 255) * b + ((fg >> shift) & 255) * a + 127) / 255)
           << shift;
  return out;
}

static bool cpu_frame(Grid *g, int cols, int rows, bool verify) {
  const int w = g->window.width, h = g->window.height, n = g->tile,
            unit = n / 2;
  if (w <= 0 || h <= 0 || (int64_t)w * h > 64000000)
    return false;
  size_t count = (size_t)w * h;
  if (count > g->capacity) {
    uint32_t *next = realloc(g->pixels, count * sizeof(uint32_t));
    if (!next)
      return false;
    g->pixels = next;
    g->capacity = count;
  }
  for (size_t i = 0; i < count; ++i)
    g->pixels[i] = 0x0e1117;
  for (int r = 0; r < rows && r * n < h; ++r) {
    for (int c = 0; c < cols && c * unit < w; ++c) {
      Item cell = g->items[r * cols + c];
      unsigned f = cell.flags;
      if (f & 32)
        continue;
      int width = (f & 16) ? n : unit;
      if (width > w - c * unit)
        width = w - c * unit;
      const uint8_t *base = g->masks + (cell.slots & 65535) * n * n;
      const uint8_t *mark = g->masks + (cell.slots >> 16) * n * n;
      for (int y = 0; y < n && r * n + y < h; ++y) {
        uint32_t *row = g->pixels + (size_t)(r * n + y) * w + c * unit;
        int skew = (f & 8) ? (int)((y + .5f - unit) * .17f) : 0;
        bool rule = ((f & 2) && y == n - 2) || ((f & 4) && y == unit);
        for (int x = 0; x < width; ++x) {
          int u = x + skew, k = y * n + u;
          unsigned a = 0;
          if (u >= 0 && u < n)
            a = base[k] > mark[k] ? base[k] : mark[k];
          if ((f & 1) && u > 0 && u <= n && base[k - 1] * 4u / 5 > a)
            a = base[k - 1] * 4u / 5;
          if (rule || ((f & 64) && (x < 2 || x + .5f < unit * .12f)))
            a = 255;
          row[x] = cpu_mix(cell.bg, cell.fg, a);
        }
      }
    }
  }
  if (verify) {
    if (w < unit || h < n)
      return false;
    int ink = 0, empty = 0;
    for (int y = 0; y < n; ++y)
      for (int x = 0; x < unit; ++x) {
        unsigned v = g->pixels[y * w + x] & 255;
        ink += v > 96;
        empty += v < 16;
      }
    fprintf(stderr, "CPU glyph: %d ink pixels, %d background, %u cached jobs\n",
            ink, empty, g->dispatched);
    if (!ink || !empty)
      return false;
  }
  return present_cpu(&g->window, g->pixels, verify);
}
