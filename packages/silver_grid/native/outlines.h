// Geometry only. Coverage, antialiasing and compositing run on the GPU.
typedef struct {
  float x, y;
} Point;
typedef struct {
  Point a, b;
} Edge;
typedef struct {
  Edge *edges;
  size_t count, capacity, first;
  Point pen, start;
  bool failed;
} Path;
static void line(Path *p, Point b) {
  if (p->count - p->first >= 8192) {
    p->failed = true;
    return;
  }
  if (p->count == p->capacity) {
    size_t cap = p->capacity ? p->capacity * 2 : 8192;
    Edge *mem = realloc(p->edges, cap * sizeof(Edge));
    if (!mem) {
      p->failed = true;
      return;
    }
    p->capacity = cap;
    p->edges = mem;
  }
  p->edges[p->count++] = (Edge){p->pen, b};
  p->pen = b;
}
static Point mix(Point a, Point b, float u) {
  return (Point){a.x + (b.x - a.x) * u, a.y + (b.y - a.y) * u};
}
static void quadratic(Path *p, Point b, Point c) {
  Point a = p->pen;
  float dx = a.x - 2 * b.x + c.x, dy = a.y - 2 * b.y + c.y;
  int n = 1;
  while (n < 32 && (fabsf(dx) + fabsf(dy)) > 0.25f * n * n)
    n *= 2;
  for (int i = 1; i <= n; i++) {
    float t = (float)i / n;
    line(p, mix(mix(a, b, t), mix(b, c, t), t));
  }
}
static void cubic(Path *p, Point b, Point c, Point d) {
  Point a = p->pen;
  for (int i = 1; i <= 16; i++) {
    float t = (float)i / 16;
    Point x = mix(b, c, t);
    line(p, mix(mix(mix(a, b, t), x, t), mix(x, mix(c, d, t), t), t));
  }
}
static void fit(Path *p, int width, int height, float advance, bool mark) {
  if (p->first == p->count)
    return;
  float xmin = 1e9f, xmax = -1e9f, ymin = 1e9f, ymax = -1e9f;
  for (size_t i = p->first; i < p->count; i++) {
    Point v = p->edges[i].a;
    xmin = fminf(xmin, v.x);
    xmax = fmaxf(xmax, v.x);
    ymin = fminf(ymin, v.y);
    ymax = fmaxf(ymax, v.y);
  }
  float ax = mark ? xmin : fminf(0, xmin);
  float span = (mark ? xmax : fmaxf(xmax, advance)) - ax;
  float scale = fminf(1.f, fminf((width - 0.5f) / fmaxf(1.f, span),
                                 (height - 1.f) / fmaxf(1.f, ymax - ymin)));
  float ox = (width - span * scale) * 0.5f - ax * scale;
  float oy = fmaxf(ymax * scale + .5f,
                   fminf(height * .78f, height - .5f + ymin * scale));
#ifdef _WIN32
  // Preserve GDI's hinted stem positions and baseline in device pixels.
  // A fractional translation or re-fitting the advance undoes hinting.
  if (!mark && xmax - xmin <= width && ymax - ymin <= height) {
    scale = 1.f;
    ox = roundf((width - advance) * .5f);
    ox = fminf(width - xmax, fmaxf(-xmin, ox));
    oy = fminf(height + ymin, fmaxf(ymax, roundf(height * .78f)));
  }
#endif
  for (size_t i = p->first; i < p->count; i++) {
    Edge *e = &p->edges[i];
    e->a = (Point){ox + scale * e->a.x, oy - scale * e->a.y};
    e->b = (Point){ox + scale * e->b.x, oy - scale * e->b.y};
  }
}
#ifdef _WIN32
typedef struct {
  HFONT font, previous;
} Fonts;
static void fonts_close(Fonts *f, Platform *w) {
  if (f->font) {
    SelectObject(w->dc, f->previous);
    DeleteObject(f->font);
  }
}
static bool fonts_init(Fonts *f, Platform *w, int tile) {
  f->font =
      CreateFontW(-tile * 4 / 5, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                  DEFAULT_CHARSET, OUT_TT_ONLY_PRECIS, CLIP_DEFAULT_PRECIS,
                  DEFAULT_QUALITY, FIXED_PITCH, L"Consolas");
  if (!f->font)
    return false;
  f->previous = SelectObject(w->dc, f->font);
  return f->previous != NULL;
}
static float unit(FIXED a) { return a.value + (float)a.fract / 65536.f; }
static Point point(POINTFX a) { return (Point){unit(a.x), unit(a.y)}; }
static bool outline(Fonts *f, Platform *w, Path *p, uint32_t cp, int width,
                    int tile, bool mark) {
  (void)f;
  MAT2 m = {.eM11.value = 1, .eM22.value = 1};
  GLYPHMETRICS gm;
  UINT format = GGO_NATIVE;
  if (cp > 65535)
    cp = 0xfffd;
  DWORD len = GetGlyphOutlineW(w->dc, cp, format, &gm, 0, NULL, &m);
  if (len == GDI_ERROR || len > (1u << 20))
    return false;
  if (!len)
    return true;
  BYTE *data = malloc(len);
  if (!data)
    return false;
  bool ok = GetGlyphOutlineW(w->dc, cp, format, &gm, len, data, &m) == len;
  for (DWORD off = 0; ok && off < len;) {
    if (len - off < sizeof(TTPOLYGONHEADER)) {
      ok = false;
      break;
    }
    TTPOLYGONHEADER *head = (void *)(data + off);
    if (head->cb < sizeof(*head) || head->cb > len - off) {
      ok = false;
      break;
    }
    p->start = p->pen = point(head->pfxStart);
    for (DWORD i = sizeof(*head); i < head->cb;) {
      DWORD prefix = offsetof(TTPOLYCURVE, apfx);
      if (head->cb - i < prefix) {
        ok = false;
        break;
      }
      TTPOLYCURVE *curve = (void *)(data + off + i);
      int n = curve->cpfx;
      if (n < 1 || n * sizeof(POINTFX) > head->cb - i - prefix) {
        ok = false;
        break;
      }
      const POINTFX *v = curve->apfx;
      if (curve->wType == TT_PRIM_LINE) {
        for (int k = 0; k < n; k++)
          line(p, point(v[k]));
      } else if (curve->wType == TT_PRIM_QSPLINE && n >= 2) {
        for (int k = 0; k < n - 1; k++) {
          Point q = point(v[k]), r = point(v[k + 1]);
          quadratic(p, q, k + 2 == n ? r : mix(q, r, .5f));
        }
      } else if (curve->wType == TT_PRIM_CSPLINE && n % 3 == 0) {
        for (int k = 0; k < n; k += 3)
          cubic(p, point(v[k]), point(v[k + 1]), point(v[k + 2]));
      } else {
        ok = false;
        break;
      }
      i += prefix + n * sizeof(POINTFX);
    }
    line(p, p->start);
    off += head->cb;
  }
  free(data);
  if (ok)
    fit(p, width, tile, gm.gmCellIncX, mark);
  return ok;
}
#else
#include <fontconfig/fontconfig.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_OUTLINE_H
typedef struct {
  FT_Library lib;
  FcFontSet *set;
  FT_Face faces[64];
} Fonts;
static bool fonts_init(Fonts *f, Platform *w, int tile) {
  (void)w;
  (void)tile;
  if (FT_Init_FreeType(&f->lib))
    return false;
  FcPattern *pat = FcNameParse((const FcChar8 *)"monospace");
  if (!pat)
    return false;
  FcConfigSubstitute(NULL, pat, FcMatchPattern);
  FcDefaultSubstitute(pat);
  FcResult res;
  f->set = FcFontSort(NULL, pat, FcTrue, NULL, &res);
  FcPatternDestroy(pat);
  return f->set && f->set->nfont;
}
static void fonts_close(Fonts *f, Platform *w) {
  (void)w;
  for (int i = 0; i < 64; i++)
    if (f->faces[i])
      FT_Done_Face(f->faces[i]);
  if (f->lib)
    FT_Done_FreeType(f->lib);
  if (f->set)
    FcFontSetDestroy(f->set);
}
static Point point(const FT_Vector *v) {
  return (Point){v->x / 64.f, v->y / 64.f};
}
static int move_cb(const FT_Vector *v, void *arg) {
  Path *p = arg;
  p->pen = p->start = point(v);
  return 0;
}
static int line_cb(const FT_Vector *v, void *arg) {
  line(arg, point(v));
  return 0;
}
static int quad_cb(const FT_Vector *v, const FT_Vector *to, void *arg) {
  quadratic(arg, point(v), point(to));
  return 0;
}
static int cubic_cb(const FT_Vector *a, const FT_Vector *b, const FT_Vector *to,
                    void *arg) {
  cubic(arg, point(a), point(b), point(to));
  return 0;
}
static bool outline(Fonts *f, Platform *w, Path *p, uint32_t cp, int width,
                    int tile, bool mark) {
  (void)w;
  for (int i = 0; i < f->set->nfont && i < 64; i++) {
    FcPattern *pat = f->set->fonts[i];
    FcCharSet *cs = NULL;
    if (FcPatternGetCharSet(pat, FC_CHARSET, 0, &cs) != FcResultMatch ||
        !FcCharSetHasChar(cs, cp))
      continue;
    if (!f->faces[i]) {
      FcChar8 *file;
      int index = 0;
      FcPatternGetInteger(pat, FC_INDEX, 0, &index);
      if (FcPatternGetString(pat, FC_FILE, 0, &file) != FcResultMatch ||
          FT_New_Face(f->lib, (const char *)file, index, &f->faces[i]))
        continue;
    }
    FT_Face face = f->faces[i];
    FT_UInt glyph = FT_Get_Char_Index(face, cp);
    if (!glyph || FT_Set_Pixel_Sizes(face, 0, tile * 4 / 5) ||
        FT_Load_Glyph(face, glyph, FT_LOAD_NO_BITMAP | FT_LOAD_NO_HINTING) ||
        face->glyph->format != FT_GLYPH_FORMAT_OUTLINE)
      continue;
    FT_Outline_Funcs callbacks = {move_cb, line_cb, quad_cb, cubic_cb, 0, 0};
    if (FT_Outline_Decompose(&face->glyph->outline, &callbacks, p)) {
      p->count = p->first;
      continue;
    }
    fit(p, width, tile, face->glyph->advance.x / 64.f, mark);
    return true;
  }
  return false;
}
#endif
