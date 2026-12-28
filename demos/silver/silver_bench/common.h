#include <array>
#include <chrono>
#include <cstdio>
#include <cstring>
using Clock = std::chrono::steady_clock;
static long long ns(Clock::time_point t) {
  return std::chrono::duration_cast<std::chrono::nanoseconds>(Clock::now() - t)
      .count();
}
static void report(const char *key, long long t, int count, int checksum) {
  fprintf(stderr, "%s %lld %d %d\n", key, t, count, checksum);
}
struct Case {
  const char *name;
  const char *text;
  int width;
};
static const Case cases[] = {
    {"ascii", "Order #1482  USD 297.50", 0},
    {"mixed", "Hello café שלום 1234 Мир", 0},
    {"cjk", "窗口管理与文字渲染性能测试支持中文排版", 0},
    {"wrap",
     "The quick brown fox jumps over the lazy dog. Silver measures line "
     "breaks, text layout and cached glyphs at a fixed width.",
     300}};
static int offset(int i) { return i % 64 <= 32 ? i % 64 : 64 - i % 64; }
