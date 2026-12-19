typedef struct {
  int kind, x, y, detail;
  const char *text;
} Input;
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <wchar.h>
#include <windows.h>
#include <windowsx.h>
#define API __declspec(dllexport)
typedef struct {
  HWND hwnd;
  HDC dc;
  HGLRC context;
  int width, height, scale;
  bool closed;
  Input q[256];
  unsigned first, count;
  char bytes[8];
  WCHAR high;
  char *paste;
} Platform;
static void post(Platform *p, int kind, int x, int y, int d) {
  if (p->count == 256) {
    p->closed = true;
    return;
  }
  p->q[(p->first + p->count++) % 256] = (Input){kind, x, y, d, NULL};
}
static int key(int k) {
  switch (k) {
  case VK_OEM_2:
    return '/';
  case VK_OEM_4:
    return '[';
  case VK_OEM_6:
    return ']';
  case VK_LEFT:
    return 0xff51;
  case VK_UP:
    return 0xff52;
  case VK_RIGHT:
    return 0xff53;
  case VK_DOWN:
    return 0xff54;
  case VK_HOME:
    return 0xff50;
  case VK_END:
    return 0xff57;
  case VK_PRIOR:
    return 0xff55;
  case VK_NEXT:
    return 0xff56;
  case VK_BACK:
    return 0xff08;
  case VK_DELETE:
    return 0xffff;
  case VK_RETURN:
    return 0xff0d;
  case VK_TAB:
    return 0xff09;
  case VK_ESCAPE:
    return 0xff1b;
  default:
    return k >= VK_F1 && k <= VK_F12 ? 0xffbe + (k - VK_F1) : k;
  }
}
static LRESULT CALLBACK dispatch(HWND hwnd, UINT msg, WPARAM w, LPARAM l) {
  Platform *p = (Platform *)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
  if (msg == WM_NCCREATE) {
    p = ((CREATESTRUCTW *)l)->lpCreateParams;
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)p);
  }
  if (!p)
    return DefWindowProcW(hwnd, msg, w, l);
  switch (msg) {
  case WM_CLOSE:
    post(p, 1, 0, 0, 0);
    return 0;
  case WM_DPICHANGED: {
    RECT *bounds = (RECT *)l;
    p->scale = MulDiv(HIWORD(w), 120, 96);
    SetWindowPos(hwnd, NULL, bounds->left, bounds->top,
                 bounds->right - bounds->left, bounds->bottom - bounds->top,
                 SWP_NOACTIVATE | SWP_NOZORDER);
    post(p, 2, p->width, p->height, 0);
    return 0;
  }
  case WM_SIZE:
    if (w != SIZE_MINIMIZED) {
      p->width = LOWORD(l);
      p->height = HIWORD(l);
      post(p, 2, p->width, p->height, 0);
    }
    return 0;
  case WM_PAINT:
    ValidateRect(hwnd, NULL);
    post(p, 2, p->width, p->height, 0);
    return 0;
  case WM_SYSKEYDOWN:
    // Keep system shortcuts, including Alt+F4, with DefWindowProc.
    if (w != VK_BACK || !(l & (1L << 29)))
      return DefWindowProcW(hwnd, msg, w, l);
    // fall through
  case WM_KEYDOWN:
    post(p, 3, key((int)w),
         (msg == WM_SYSKEYDOWN ? 4 : 0) |
             ((GetKeyState(VK_CONTROL) & 0x8000) ? 2 : 0) |
             ((GetKeyState(VK_SHIFT) & 0x8000) ? 1 : 0),
         0);
    return 0;
  case WM_SYSCHAR:
    if (w == '\b')
      return 0;
    return DefWindowProcW(hwnd, msg, w, l);
  case WM_CHAR:
    if (w >= 0xd800 && w <= 0xdbff)
      p->high = (WCHAR)w;
    else {
      if (w >= 32 && w != 127 && !(GetKeyState(VK_CONTROL) & 0x8000))
        post(p, 4, (int)w, p->high, 0);
      p->high = 0;
    }
    return 0;
  case WM_RBUTTONDOWN:
    post(p, 5, GET_X_LPARAM(l), GET_Y_LPARAM(l), 3);
    return 0;
  case WM_RBUTTONUP:
    post(p, 7, GET_X_LPARAM(l), GET_Y_LPARAM(l), 3);
    return 0;
  case WM_LBUTTONDOWN:
    SetCapture(hwnd);
    post(p, 5, GET_X_LPARAM(l), GET_Y_LPARAM(l), 1);
    return 0;
  case WM_LBUTTONUP:
    ReleaseCapture();
    post(p, 7, GET_X_LPARAM(l), GET_Y_LPARAM(l), 1);
    return 0;
  case WM_MOUSEMOVE:
    post(p, 6, GET_X_LPARAM(l), GET_Y_LPARAM(l), 0);
    return 0;
  case WM_MOUSEWHEEL:
    post(p, 8, GET_WHEEL_DELTA_WPARAM(w) / WHEEL_DELTA, 0, 0);
    return 0;
  case WM_KILLFOCUS:
    post(p, 9, 0, 0, 0);
    return 0;
  }
  return DefWindowProcW(hwnd, msg, w, l);
}
static bool platform_open(Platform *p, const char *title, bool decorated,
                          bool cpu) {
  HMODULE user = GetModuleHandleW(L"user32.dll");
  BOOL(WINAPI * aware)(HANDLE) =
      (void *)GetProcAddress(user, "SetProcessDpiAwarenessContext");
  UINT(WINAPI * dpi_for_window)(HWND) =
      (void *)GetProcAddress(user, "GetDpiForWindow");
  if (!aware || !aware((HANDLE)(intptr_t)-4)) // PER_MONITOR_AWARE_V2
    SetProcessDPIAware();
  HINSTANCE instance = GetModuleHandleW(NULL);
  WNDCLASSW cls = {.style = CS_OWNDC,
                   .lpfnWndProc = dispatch,
                   .hInstance = instance,
                   .hCursor = LoadCursorW(NULL, MAKEINTRESOURCEW(32512)),
                   .lpszClassName = L"SilverGrid"};
  if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS)
    return false;
  WCHAR label[256];
  if (!MultiByteToWideChar(CP_UTF8, 0, title, -1, label, 256))
    return false;
  p->hwnd = CreateWindowExW(
      0, cls.lpszClassName, label, decorated ? WS_OVERLAPPEDWINDOW : WS_POPUP,
      CW_USEDEFAULT, CW_USEDEFAULT, 1100, 760, NULL, NULL, instance, p);
  if (!p->hwnd)
    return false;
  p->dc = GetDC(p->hwnd);
  if (!p->dc)
    return false;
  UINT dpi = dpi_for_window ? dpi_for_window(p->hwnd) : 0;
  if (!dpi)
    dpi = GetDeviceCaps(p->dc, LOGPIXELSX);
  // Wine Wayland can expose a 96-DPI desktop while mapping the client
  // area 1:1 to physical pixels on a fractional-scale display.
  WCHAR hint[16];
  DWORD len = GetEnvironmentVariableW(L"SILVER_GRID_DPI", hint, 16);
  if (len && len < 16) {
    WCHAR *end;
    long requested = wcstol(hint, &end, 10);
    if (!*end && requested >= 72 && requested <= 384)
      dpi = (UINT)requested;
  }
  p->scale = MulDiv(dpi, 120, 96);
  if (dpi != 96)
    SetWindowPos(p->hwnd, NULL, 0, 0, MulDiv(1100, dpi, 96),
                 MulDiv(760, dpi, 96),
                 SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER);
  if (cpu)
    return true;
  PIXELFORMATDESCRIPTOR pf = {.nSize = sizeof(pf),
                              .nVersion = 1,
                              .dwFlags = PFD_DRAW_TO_WINDOW |
                                         PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
                              .iPixelType = PFD_TYPE_RGBA,
                              .cColorBits = 32};
  int fmt = ChoosePixelFormat(p->dc, &pf);
  if (!fmt || !SetPixelFormat(p->dc, fmt, &pf))
    return false;
  p->context = wglCreateContext(p->dc);
  if (!p->context || !wglMakeCurrent(p->dc, p->context))
    return false;
  return true;
}
static void platform_close(Platform *p) {
  if (p->context) {
    wglMakeCurrent(NULL, NULL);
    wglDeleteContext(p->context);
  }
  if (p->dc)
    ReleaseDC(p->hwnd, p->dc);
  if (p->hwnd)
    DestroyWindow(p->hwnd);
  free(p->paste);
}
static bool platform_ready(Platform *p) {
  (void)p;
  return true;
}
static void platform_show(Platform *p) { ShowWindow(p->hwnd, SW_SHOW); }
static bool present_cpu(Platform *p, const uint32_t *pixels, bool verify) {
  (void)verify;
  BITMAPINFO info = {.bmiHeader = {.biSize = sizeof(BITMAPINFOHEADER),
                                   .biWidth = p->width,
                                   .biHeight = -p->height,
                                   .biPlanes = 1,
                                   .biBitCount = 32,
                                   .biCompression = BI_RGB}};
  return SetDIBitsToDevice(p->dc, 0, 0, p->width, p->height, 0, 0, 0, p->height,
                           pixels, &info, DIB_RGB_COLORS) != 0;
}
static bool swap_frame(Platform *p) { return SwapBuffers(p->dc) != 0; }
static void platform_wait(Platform *p, int ms) {
  if (!p->count && !p->closed)
    MsgWaitForMultipleObjects(0, NULL, FALSE, ms < 0 ? INFINITE : (DWORD)ms,
                              QS_ALLINPUT);
}
static int next_event(Platform *p, Input *event) {
  MSG msg;
  while (!p->count && PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
    TranslateMessage(&msg);
    DispatchMessageW(&msg);
  }
  if (p->closed)
    return 1;
  if (!p->count)
    return 0;
  *event = p->q[p->first++ % 256];
  p->count--;
  if (event->kind == 4) {
    WCHAR value[3] = {0};
    if (event->y) {
      value[0] = event->y;
      value[1] = event->x;
    } else
      value[0] = event->x;
    if (!WideCharToMultiByte(CP_UTF8, 0, value, -1, p->bytes, sizeof(p->bytes),
                             NULL, NULL))
      return 0;
    event->text = p->bytes;
  }
  return event->kind;
}
static bool copy_text(Platform *p, const char *s) {
  int n = MultiByteToWideChar(CP_UTF8, 0, s, -1, NULL, 0);
  if (n <= 0 || !OpenClipboard(p->hwnd))
    return false;
  HANDLE mem = GlobalAlloc(GMEM_MOVEABLE, n * sizeof(WCHAR));
  void *dst = mem ? GlobalLock(mem) : NULL;
  bool ok = dst && MultiByteToWideChar(CP_UTF8, 0, s, -1, dst, n) > 0;
  if (dst)
    GlobalUnlock(mem);
  ok = ok && EmptyClipboard() && SetClipboardData(CF_UNICODETEXT, mem) != NULL;
  if (mem && !ok)
    GlobalFree(mem);
  CloseClipboard();
  return ok;
}
static const char *paste_text(Platform *p) {
  if (!OpenClipboard(p->hwnd))
    return NULL;
  HANDLE mem = GetClipboardData(CF_UNICODETEXT);
  const WCHAR *src = mem ? GlobalLock(mem) : NULL;
  free(p->paste);
  p->paste = NULL;
  if (src) {
    size_t cap = GlobalSize(mem) / sizeof(WCHAR);
    if (cap <= 16777216 && wmemchr(src, 0, cap)) {
      int n = WideCharToMultiByte(CP_UTF8, 0, src, -1, NULL, 0, NULL, NULL);
      if (n > 0 && (p->paste = malloc(n)))
        WideCharToMultiByte(CP_UTF8, 0, src, -1, p->paste, n, NULL, NULL);
    }
    GlobalUnlock(mem);
  }
  CloseClipboard();
  return p->paste;
}
#else
#define API
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <wayland-egl.h>
typedef struct Window Window;
extern Window *sw_open(const char *, int, int);
extern Window *sw_open_mode(const char *, int, int, int);
extern void sw_close(Window *);
extern int sw_width(Window *), sw_height(Window *), sw_scale(Window *),
    sw_poll(Window *, Input *);
extern int sw_ready(Window *);
extern int sw_present(Window *, const uint8_t *, int, int, int);
extern void sw_wait(Window *, int);
extern int sw_copy(Window *, const char *);
extern const char *sw_paste(Window *);
extern struct wl_surface *sw_egl_surface(Window *);
extern struct wl_display *sw_egl_display(Window *);
typedef struct {
  Window *win;
  bool cpu;
  const uint32_t *pending;
  EGLDisplay display;
  EGLSurface surface;
  EGLContext context;
  struct wl_egl_window *egl;
  int width, height, scale;
} Platform;
static bool configure(Platform *p) {
  p->width = sw_width(p->win);
  p->height = sw_height(p->win);
  p->scale = sw_scale(p->win);
  if (p->cpu)
    return true;
  struct wl_surface *surface = sw_egl_surface(p->win);
  if (!surface)
    return false;
  if (!p->egl)
    p->egl = wl_egl_window_create(surface, p->width, p->height);
  else
    wl_egl_window_resize(p->egl, p->width, p->height, 0, 0);
  return p->egl != NULL;
}
static bool platform_open(Platform *p, const char *title, bool decorated,
                          bool cpu) {
  p->cpu = cpu;
  p->win = decorated ? sw_open(title, 1100, 760)
                     : sw_open_mode(title, 1100, 760, 2 /* DECOR_HIDDEN */);
  if (!p->win || !configure(p))
    return false;
  if (cpu)
    return true;
  p->display = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR,
                                     sw_egl_display(p->win), NULL);
  if (!p->display || !eglInitialize(p->display, NULL, NULL) ||
      !eglBindAPI(EGL_OPENGL_API))
    return false;
  EGLConfig cfg;
  EGLint n;
  EGLint attrs[] = {EGL_SURFACE_TYPE,
                    EGL_WINDOW_BIT,
                    EGL_RENDERABLE_TYPE,
                    EGL_OPENGL_BIT,
                    EGL_RED_SIZE,
                    8,
                    EGL_GREEN_SIZE,
                    8,
                    EGL_BLUE_SIZE,
                    8,
                    EGL_NONE};
  EGLint ctx[] = {EGL_CONTEXT_MAJOR_VERSION, 4, EGL_CONTEXT_MINOR_VERSION, 3,
                  EGL_NONE};
  if (!eglChooseConfig(p->display, attrs, &cfg, 1, &n) || n < 1)
    return false;
  p->surface = eglCreateWindowSurface(p->display, cfg,
                                      (EGLNativeWindowType)p->egl, NULL);
  p->context = eglCreateContext(p->display, cfg, EGL_NO_CONTEXT, ctx);
  return p->surface && p->context &&
         eglMakeCurrent(p->display, p->surface, p->surface, p->context);
}
static void platform_close(Platform *p) {
  if (p->display) {
    eglMakeCurrent(p->display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (p->context)
      eglDestroyContext(p->display, p->context);
    if (p->surface)
      eglDestroySurface(p->display, p->surface);
    eglTerminate(p->display);
  }
  if (p->egl)
    wl_egl_window_destroy(p->egl);
  if (p->win)
    sw_close(p->win);
}
static bool platform_ready(Platform *p) { return !p->cpu || sw_ready(p->win); }
static void platform_show(Platform *p) { (void)p; }
static bool present_cpu(Platform *p, const uint32_t *pixels, bool verify) {
  // The compositor can suspend callbacks while occluded. Keep only the
  // latest owned framebuffer and flush it on the next callback or poll.
  p->pending = NULL;
  if (p->width != sw_width(p->win) || p->height != sw_height(p->win))
    return !verify; // A resize event requests a fresh frame.
  if (!verify && !sw_ready(p->win)) {
    p->pending = pixels;
    return true;
  }
  return sw_present(p->win, (const uint8_t *)pixels, p->width, p->height, 1);
}
static bool swap_frame(Platform *p) {
  return eglSwapBuffers(p->display, p->surface);
}
static void platform_wait(Platform *p, int ms) { sw_wait(p->win, ms); }
static int next_event(Platform *p, Input *event) {
  int kind = sw_poll(p->win, event);
  if (kind == 2) {
    p->pending = NULL;
    if (!configure(p))
      return 12;
  } else if (p->pending && sw_ready(p->win) &&
             !present_cpu(p, p->pending, false)) {
    return 12;
  }
  return kind;
}
static bool copy_text(Platform *p, const char *s) {
  return sw_copy(p->win, s) != 0;
}
static const char *paste_text(Platform *p) { return sw_paste(p->win); }
#endif
