// Native microexperiment only. Run via simd_byte_search.py --bench.
#define _POSIX_C_SOURCE 200809L
#include <immintrin.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include "tables.h"

static inline uint32_t compare_mask(__m256i x) {
    __m256i ctrl = _mm256_cmpeq_epi8(_mm256_min_epu8(x, _mm256_set1_epi8(31)), x);
    __m256i q = _mm256_cmpeq_epi8(x, _mm256_set1_epi8(34));
    __m256i bs = _mm256_cmpeq_epi8(x, _mm256_set1_epi8(92));
    return _mm256_movemask_epi8(_mm256_or_si256(_mm256_or_si256(ctrl, q), bs));
}

static inline uint32_t table_mask(__m256i y, const unsigned char *table) {
    __m256i t = _mm256_broadcastsi128_si256(_mm_loadu_si128((const __m128i *)table));
    return _mm256_movemask_epi8(_mm256_cmpeq_epi8(y, _mm256_shuffle_epi8(t, y)));
}

static inline uint32_t max_mask(__m256i x) {
    return table_mask(_mm256_max_epu8(x, _mm256_set1_epi8(MAX_ARG)), max_table);
}

static inline uint32_t subs_mask(__m256i x) {
    return table_mask(_mm256_subs_epu8(x, _mm256_set1_epi8(SUBS_ARG)), subs_table);
}

enum { BYTES = 65536, REPEATS = 1024, SAMPLES = 15 };
static unsigned char data[BYTES];
static uint32_t output[BYTES / 32];

static __m256i load(size_t i) { return _mm256_loadu_si256((const __m256i *)(data + i)); }

// Each pass either produces every mask or searches for the first event per record.
#define DEFINE_PASS(name)                                                                          \
    static __attribute__((noinline)) void name(size_t stride) {                                    \
        if (!stride) {                                                                             \
            for (size_t i = 0; i < BYTES; i += 32)                                                 \
                output[i / 32] = name##_mask(load(i));                                             \
            return;                                                                                \
        }                                                                                          \
        size_t out = 0;                                                                            \
        for (size_t i = 0; i < BYTES; i += stride) {                                               \
            size_t j = 0;                                                                          \
            for (; j < stride; j += 32) {                                                          \
                uint32_t mask = name##_mask(load(i + j));                                          \
                if (mask) {                                                                        \
                    j += __builtin_ctz(mask);                                                      \
                    break;                                                                         \
                }                                                                                  \
            }                                                                                      \
            output[out++] = j;                                                                     \
        }                                                                                          \
    }
DEFINE_PASS(compare)
DEFINE_PASS(max)
DEFINE_PASS(subs)

static uint64_t now_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts))
        abort();
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static int by_time(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

static void run(size_t stride, size_t hit) {
    if (stride && (stride % 32 || BYTES % stride || hit > stride))
        abort();
    void (*passes[])(size_t) = {compare, max, subs};
    const char *names[] = {"compare", "max", "subs"};
    uint64_t elapsed[3][SAMPLES];
    size_t count = BYTES / (stride ? stride : 32);
    for (size_t i = 0; i < BYTES; ++i)
        data[i] = !stride ? (unsigned char)(i * 73) : (i % stride == hit ? '"' : 'a');
    for (int p = 0; p < 3; ++p) {
        passes[p](stride);
        for (size_t i = 0; i < count; ++i) {
            uint32_t expected = 0;
            if (stride) {
                expected = hit;
            } else {
                for (unsigned j = 0; j < 32; ++j) {
                    unsigned b = data[i * 32 + j];
                    expected |= (uint32_t)(b < 32 || b == 34 || b == 92) << j;
                }
            }
            if (output[i] != expected)
                abort();
        }
    }
    for (int s = 0; s < SAMPLES; ++s) {
        for (int k = 0; k < 3; ++k) {
            int p = (s + k) % 3;
            uint64_t start = now_ns();
            for (int r = 0; r < REPEATS; ++r) {
                passes[p](stride);
                __asm__ volatile("" ::: "memory");
            }
            elapsed[p][s] = now_ns() - start;
        }
    }
    printf("stride=%zu hit=%zu, ns/output (median [min, max])\n", stride, hit);
    for (int p = 0; p < 3; ++p) {
        qsort(elapsed[p], SAMPLES, sizeof(uint64_t), by_time);
        double n = (double)REPEATS * count;
        printf("  %s %.3f [%.3f, %.3f]\n", names[p], elapsed[p][SAMPLES / 2] / n, elapsed[p][0] / n,
               elapsed[p][SAMPLES - 1] / n);
    }
}

int main(void) {
    for (int x = 0; x < 256; ++x) {
        for (unsigned lane = 0; lane < 32; ++lane) {
            for (unsigned j = 0; j < 32; ++j)
                data[j] = j == lane ? x : 'a';
            uint32_t want = (uint32_t)(x < 32 || x == 34 || x == 92) << lane;
            __m256i v = load(0);
            if (compare_mask(v) != want || max_mask(v) != want || subs_mask(v) != want)
                abort();
        }
    }
    run(0, 0);
    run(32, 4);
    run(128, 127);
    run(1024, 1023);
    run(1024, 1024);
}
