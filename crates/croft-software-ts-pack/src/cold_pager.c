#define _GNU_SOURCE
#define ZSTD_STATIC_LINKING_ONLY

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include "zstd.h"

#if defined(__linux__)
#define COLD_HOT_FN __attribute__((section(".text.hot")))
#else
#define COLD_HOT_FN
#endif

/* Fast C zstd one-shot decompressor shared with `src/ts_pack.rs` so bundled
 * tree-sitter parse tables inflate at ~1.5 GB/s (~1 ms instead of ~12 ms in
 * pure-Rust ruzstd). Thread-safe because ZSTD_decompress allocates a local
 * context per call. */
COLD_HOT_FN
size_t croft_zstd_decompress(void *dst, size_t dst_cap, const void *src, size_t src_len) {
    size_t rc = ZSTD_decompress(dst, dst_cap, src, src_len);
    if (ZSTD_isError(rc)) {
        return (size_t)-1;
    }
    return rc;
}

/* Minimal standalone zero-malloc LZMA1 raw-stream decoder (supports any
 * lc/lp/pb with lc + lp <= 4; byte 0 of `src` is the 1-byte LZMA properties
 * byte `(pb * 5 + lp) * 9 + lc`, followed by the raw LZMA1 bitstream produced
 * by Python `lzma.FORMAT_RAW` / `FILTER_LZMA1`).
 * Used both for cold ELF regions (zero heap allocation, async-signal-safe)
 * and cold bundled tree-sitter parse tables (~3 KB `.text`). */
struct LzmaProbs {
    uint16_t is_match[12][16];
    uint16_t is_rep[12];
    uint16_t is_rep_g0[12];
    uint16_t is_rep_g1[12];
    uint16_t is_rep_g2[12];
    uint16_t is_rep0_long[12][16];
    uint16_t pos_slot[4][64];
    uint16_t spec_pos[116];
    uint16_t align[16];
    uint16_t len_choice;
    uint16_t len_choice2;
    uint16_t len_low[16][8];
    uint16_t len_mid[16][8];
    uint16_t len_high[256];
    uint16_t rep_choice;
    uint16_t rep_choice2;
    uint16_t rep_low[16][8];
    uint16_t rep_mid[16][8];
    uint16_t rep_high[256];
    uint16_t literal[16 * 768];
};

struct LzmaRC {
    const uint8_t *p;
    const uint8_t *end;
    uint32_t range;
    uint32_t code;
    uint32_t overread;
};

__attribute__((always_inline))
static inline void lzma_norm(struct LzmaRC *rc) {
    if (rc->range < (1u << 24)) {
        rc->range <<= 8;
        if (rc->p < rc->end) {
            rc->code = (rc->code << 8) | *rc->p++;
        } else {
            rc->code <<= 8;
            rc->overread++;
        }
    }
}

__attribute__((always_inline))
static inline uint32_t lzma_bit(struct LzmaRC *rc, uint16_t *prob) {
    uint32_t p = *prob;
    uint32_t bound = (rc->range >> 11) * p;
    if (rc->code < bound) {
        rc->range = bound;
        *prob = (uint16_t)(p + ((2048u - p) >> 5));
        lzma_norm(rc);
        return 0;
    } else {
        rc->range -= bound;
        rc->code -= bound;
        *prob = (uint16_t)(p - (p >> 5));
        lzma_norm(rc);
        return 1;
    }
}

static uint32_t lzma_tree(struct LzmaRC *rc, uint16_t *probs, int bits) {
    uint32_t m = 1;
    for (int i = 0; i < bits; i++) {
        m = (m << 1) | lzma_bit(rc, &probs[m]);
    }
    return m - (1u << bits);
}

static uint32_t lzma_tree_rev(struct LzmaRC *rc, uint16_t *probs, int bits) {
    uint32_t m = 1;
    uint32_t sym = 0;
    for (int i = 0; i < bits; i++) {
        uint32_t b = lzma_bit(rc, &probs[m]);
        m = (m << 1) | b;
        sym |= (b << i);
    }
    return sym;
}

static uint32_t lzma_direct(struct LzmaRC *rc, int bits) {
    uint32_t res = 0;
    for (int i = 0; i < bits; i++) {
        rc->range >>= 1;
        uint32_t t = (rc->code - rc->range) >> 31;
        rc->code -= rc->range & (t - 1u);
        res = (res << 1) | (1u - t);
        lzma_norm(rc);
    }
    return res;
}

static uint32_t lzma_decode_len(
    struct LzmaRC *rc,
    uint16_t *choice,
    uint16_t *choice2,
    uint16_t low[16][8],
    uint16_t mid[16][8],
    uint16_t high[256],
    uint32_t pos_state
) {
    if (!lzma_bit(rc, choice)) {
        return lzma_tree(rc, low[pos_state], 3);
    }
    if (!lzma_bit(rc, choice2)) {
        return 8u + lzma_tree(rc, mid[pos_state], 3);
    }
    return 16u + lzma_tree(rc, high, 8);
}

static size_t lzma1_decode_with_probs(
    uint8_t *dst,
    size_t dst_len,
    const uint8_t *src,
    size_t src_len,
    struct LzmaProbs *pr
) {
    if (src_len < 6) {
        return (size_t)-1;
    }
    uint32_t prop = src[0];
    if (prop >= 9 * 5 * 5) {
        return (size_t)-1;
    }
    uint32_t lc = prop % 9u;
    uint32_t rem = prop / 9u;
    uint32_t lp = rem % 5u;
    uint32_t pb = rem / 5u;
    if (lc + lp > 4u) {
        return (size_t)-1;
    }
    if (src[1] != 0) {
        return (size_t)-1;
    }

    uint16_t *raw_pr = (uint16_t *)pr;
    size_t n_pr = sizeof(*pr) / sizeof(uint16_t);
    for (size_t i = 0; i < n_pr; i++) {
        raw_pr[i] = 1024u;
    }

    struct LzmaRC rc;
    rc.p = src + 6;
    rc.end = src + src_len;
    rc.range = 0xFFFFFFFFu;
    rc.code = ((uint32_t)src[2] << 24) | ((uint32_t)src[3] << 16) |
              ((uint32_t)src[4] << 8) | (uint32_t)src[5];
    rc.overread = 0;

    uint32_t pb_mask = (1u << pb) - 1u;
    uint32_t lp_mask = (1u << lp) - 1u;
    uint32_t state = 0;
    uint32_t rep0 = 0, rep1 = 0, rep2 = 0, rep3 = 0;
    size_t pos = 0;

    while (pos < dst_len) {
        if (rc.overread > 8u) {
            return (size_t)-1;
        }
        uint32_t pos_state = (uint32_t)pos & pb_mask;
        if (!lzma_bit(&rc, &pr->is_match[state][pos_state])) {
            uint32_t prev = (pos == 0) ? 0u : (uint32_t)dst[pos - 1];
            uint32_t lit_state = (((uint32_t)pos & lp_mask) << lc) + (prev >> (8u - lc));
            uint16_t *lp_tab = &pr->literal[lit_state * 768u];
            uint32_t sym = 1;
            if (state < 7u) {
                do {
                    sym = (sym << 1) | lzma_bit(&rc, &lp_tab[sym]);
                } while (sym < 0x100u);
            } else {
                if (rep0 >= pos) {
                    return (size_t)-1;
                }
                uint32_t mb = dst[pos - 1u - rep0];
                do {
                    uint32_t mbit = (mb >> 7) & 1u;
                    mb <<= 1;
                    uint32_t bit = lzma_bit(&rc, &lp_tab[((1u + mbit) << 8) + sym]);
                    sym = (sym << 1) | bit;
                    if (mbit != bit) {
                        while (sym < 0x100u) {
                            sym = (sym << 1) | lzma_bit(&rc, &lp_tab[sym]);
                        }
                        break;
                    }
                } while (sym < 0x100u);
            }
            dst[pos++] = (uint8_t)sym;
            state = (state < 4u) ? 0u : (state < 10u) ? (state - 3u) : (state - 6u);
        } else {
            uint32_t len;
            if (lzma_bit(&rc, &pr->is_rep[state])) {
                if (!lzma_bit(&rc, &pr->is_rep_g0[state])) {
                    if (!lzma_bit(&rc, &pr->is_rep0_long[state][pos_state])) {
                        if (rep0 >= pos) {
                            return (size_t)-1;
                        }
                        dst[pos] = dst[pos - 1u - rep0];
                        pos++;
                        state = (state < 7u) ? 9u : 11u;
                        continue;
                    }
                } else {
                    uint32_t dist;
                    if (!lzma_bit(&rc, &pr->is_rep_g1[state])) {
                        dist = rep1;
                    } else {
                        if (!lzma_bit(&rc, &pr->is_rep_g2[state])) {
                            dist = rep2;
                        } else {
                            dist = rep3;
                            rep3 = rep2;
                        }
                        rep2 = rep1;
                    }
                    rep1 = rep0;
                    rep0 = dist;
                }
                len = lzma_decode_len(
                    &rc, &pr->rep_choice, &pr->rep_choice2,
                    pr->rep_low, pr->rep_mid, pr->rep_high, pos_state);
                state = (state < 7u) ? 8u : 11u;
            } else {
                rep3 = rep2;
                rep2 = rep1;
                rep1 = rep0;
                len = lzma_decode_len(
                    &rc, &pr->len_choice, &pr->len_choice2,
                    pr->len_low, pr->len_mid, pr->len_high, pos_state);
                state = (state < 7u) ? 7u : 10u;
                uint32_t lps = (len < 4u) ? len : 3u;
                uint32_t slot = lzma_tree(&rc, pr->pos_slot[lps], 6);
                if (slot < 4u) {
                    rep0 = slot;
                } else {
                    int nbits = (int)(slot >> 1) - 1;
                    uint32_t dist = (2u | (slot & 1u)) << nbits;
                    if (slot < 14u) {
                        dist += lzma_tree_rev(&rc, &pr->spec_pos[dist - slot], nbits);
                    } else {
                        dist += lzma_direct(&rc, nbits - 4) << 4;
                        dist += lzma_tree_rev(&rc, pr->align, 4);
                    }
                    if (dist == 0xFFFFFFFFu) {
                        break;
                    }
                    rep0 = dist;
                }
            }
            size_t mlen = (size_t)len + 2u;
            if (rep0 >= pos || pos + mlen > dst_len) {
                return (size_t)-1;
            }
            size_t src_pos = pos - 1u - rep0;
            for (size_t i = 0; i < mlen; i++) {
                dst[pos + i] = dst[src_pos + i];
            }
            pos += mlen;
        }
    }
    return (rc.overread > 8u) ? (size_t)-1 : pos;
}

size_t croft_lzma1_decompress(void *dst, size_t dst_len, const void *src, size_t src_len) {
    struct LzmaProbs pr;
    return lzma1_decode_with_probs((uint8_t *)dst, dst_len, (const uint8_t *)src, src_len, &pr);
}

#if defined(__linux__) && defined(__x86_64__)

#include <immintrin.h>
#include <linux/futex.h>
#include <pthread.h>
#include <signal.h>
#include <stdalign.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#define COLD_MAGIC           0x43524F4654504B31ULL /* "CROFTPK1" */
#define COLD_MAX_REGIONS     8
#define COLD_MAX_CHUNKS      8192
#define ZSTD_POOL_SLOTS      4
#define FLAG_BCJ_X86         1u
#define FLAG_USE_DICT        2u
#define FLAG_LZMA1           4u
#define FLAG_LZ4             8u
#define FLAG_BCJ_E8          16u
#define FLAG_PREWARM         32u
#define FLAG_PREWARM_TRIGGER 64u

struct ColdRegion {
    uint64_t vaddr;             /* page-aligned offset from PIE base */
    uint64_t size;              /* page-aligned byte length */
    uint32_t chunk_size;        /* power-of-2 multiple of 4096 (or >= size for whole-region) */
    uint32_t prot;              /* PROT_READ or (PROT_READ | PROT_EXEC) */
    uint32_t flags;             /* FLAG_BCJ_X86 | FLAG_USE_DICT | FLAG_LZMA1 | FLAG_LZ4 | FLAG_BCJ_E8 */
    uint32_t first_chunk_index; /* index into global chunk table */
    uint32_t num_chunks;
    uint32_t _pad;
};

struct ColdChunkDesc {
    uint32_t blob_off;  /* offset from blob_vaddr */
    uint32_t comp_size; /* compressed bytes (0 => raw uncompressed chunk) */
};

struct ColdPackMeta {
    uint64_t magic;
    uint64_t blob_vaddr;      /* offset from PIE base to compressed blob PT_LOAD */
    uint32_t dict_off;        /* offset from blob_vaddr to zstd dictionary */
    uint32_t dict_size;
    uint32_t chunk_table_off; /* offset from blob_vaddr to ColdChunkDesc[] */
    uint32_t total_chunks;
    uint32_t num_regions;
    uint32_t _pad;
    struct ColdRegion regions[COLD_MAX_REGIONS];
};

/* Patched in-place by `scripts/pack_cold_elf.py`. Kept in `.data` and referenced
 * by `croft_cold_pager_reinstall()` so `--gc-sections` never drops it. */
__attribute__((used, visibility("default"), section(".data")))
volatile struct ColdPackMeta CROFT_COLD_META = {
    .magic = COLD_MAGIC,
    .blob_vaddr = 0,
    .dict_off = 0,
    .dict_size = 0,
    .chunk_table_off = 0,
    .total_chunks = 0,
    .num_regions = 0,
    ._pad = 0,
};

extern char __ehdr_start[];

static uintptr_t g_pie_base = 0;
static struct sigaction g_prev_sa;
static int g_has_prev_sa = 0;

/* Pre-sized static BSS decompression contexts: ZERO heap allocation inside
 * the SIGSEGV handler (100% async-signal-safe), initialized lazily on first
 * use, and pooled across 4 slots so threads decompress different chunks in
 * parallel with zero global lock contention. */
static alignas(16) uint8_t g_dctx_buf[ZSTD_POOL_SLOTS][163840];
static ZSTD_DCtx *g_dctx_slots[ZSTD_POOL_SLOTS];
static _Atomic uint32_t g_dctx_busy[ZSTD_POOL_SLOTS];
static alignas(16) uint8_t g_ddict_buf[131072];
static const ZSTD_DDict *g_ddict = NULL;
static _Atomic uint32_t g_ddict_lock = 0;
static struct LzmaProbs g_lzma_probs;
static _Atomic uint32_t g_lzma_lock = 0;

/* Per-chunk state: 0 = unmapped, 1 = decompressing, 2 = ready. */
static _Atomic uint32_t g_chunk_state[COLD_MAX_CHUNKS];
static _Atomic uint32_t g_fault_chunks = 0;
static _Atomic uint64_t g_fault_bytes = 0;
static _Atomic uint32_t g_region_faults[COLD_MAX_REGIONS];

__attribute__((section(".text.hot")))
static void spin_futex_lock(_Atomic uint32_t *lk) {
    uint32_t expected = 0;
    while (!atomic_compare_exchange_weak_explicit(
        lk, &expected, 1, memory_order_acquire, memory_order_relaxed)) {
        expected = 0;
        syscall(SYS_futex, lk, FUTEX_WAIT_PRIVATE, 1, NULL, NULL, 0);
    }
}

__attribute__((section(".text.hot")))
static void spin_futex_unlock(_Atomic uint32_t *lk) {
    atomic_store_explicit(lk, 0, memory_order_release);
    syscall(SYS_futex, lk, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
}

/* Minimal zero-malloc, stateless, reentrant LZ4 raw-block decompressor (~1.2+ GB/s). */
__attribute__((section(".text.hot")))
static size_t lz4_block_decode(uint8_t *dst, size_t dst_cap, const uint8_t *src, size_t src_len) {
    const uint8_t *ip = src;
    const uint8_t *const iend = src + src_len;
    const uint8_t *const fast_iend = (src_len >= 32u) ? (iend - 32u) : src;
    uint8_t *op = dst;
    uint8_t *const oend = dst + dst_cap;
    uint8_t *const fast_oend = (dst_cap >= 48u) ? (oend - 48u) : dst;

    for (;;) {
        if (__builtin_expect(ip >= iend, 0)) {
            break;
        }
        uint32_t token = *ip++;
        size_t lit_len = token >> 4;

        if (__builtin_expect(ip < fast_iend && op < fast_oend, 1)) {
            if (__builtin_expect(lit_len < 15u, 1)) {
                memcpy(op, ip, 16);
                ip += lit_len;
                op += lit_len;
            } else {
                uint8_t s;
                do {
                    if (__builtin_expect(ip >= iend, 0)) {
                        return (size_t)-1;
                    }
                    s = *ip++;
                    lit_len += s;
                } while (s == 255u);
                if (__builtin_expect(lit_len > (size_t)(iend - ip) || lit_len > (size_t)(oend - op), 0)) {
                    return (size_t)-1;
                }
                memcpy(op, ip, lit_len);
                ip += lit_len;
                op += lit_len;
                if (ip == iend) {
                    break;
                }
                if (ip >= fast_iend || op >= fast_oend) {
                    goto slow_match;
                }
            }

            uint16_t offset;
            memcpy(&offset, ip, 2);
            ip += 2;
            const uint8_t *m = op - offset;
            size_t match_len = (token & 0x0Fu) + 4u;
            if (__builtin_expect((token & 0x0Fu) < 15u && offset >= 16u && (size_t)offset <= (size_t)(op - dst), 1)) {
                memcpy(op, m, 16);
                if (__builtin_expect(match_len > 16u, 0)) {
                    memcpy(op + 16, m + 16, 4);
                }
                op += match_len;
                continue;
            }
            if (__builtin_expect((token & 0x0Fu) < 15u && offset >= 8u && (size_t)offset <= (size_t)(op - dst), 1)) {
                memcpy(op, m, 8);
                memcpy(op + 8, m + 8, 8);
                if (__builtin_expect(match_len > 16u, 0)) {
                    memcpy(op + 16, m + 16, 4);
                }
                op += match_len;
                continue;
            }
            ip -= 2;
            goto slow_match;
        }

        if (lit_len == 15u) {
            uint8_t s;
            do {
                if (__builtin_expect(ip >= iend, 0)) {
                    return (size_t)-1;
                }
                s = *ip++;
                lit_len += s;
            } while (s == 255u);
        }
        if (__builtin_expect(lit_len > (size_t)(iend - ip) || lit_len > (size_t)(oend - op), 0)) {
            return (size_t)-1;
        }
        if (lit_len > 0u) {
            memcpy(op, ip, lit_len);
            ip += lit_len;
            op += lit_len;
        }
        if (ip == iend) {
            break;
        }

    slow_match:
        if (__builtin_expect((size_t)(iend - ip) < 2u, 0)) {
            return (size_t)-1;
        }
        uint16_t offset;
        memcpy(&offset, ip, 2);
        ip += 2;
        if (__builtin_expect(offset == 0u || (size_t)offset > (size_t)(op - dst), 0)) {
            return (size_t)-1;
        }

        size_t match_len = (token & 0x0Fu) + 4u;
        if ((token & 0x0Fu) == 15u) {
            uint8_t s;
            do {
                if (__builtin_expect(ip >= iend, 0)) {
                    return (size_t)-1;
                }
                s = *ip++;
                match_len += s;
            } while (s == 255u);
        }
        if (__builtin_expect(match_len > (size_t)(oend - op), 0)) {
            return (size_t)-1;
        }

        const uint8_t *m = op - offset;
        if (offset >= 8u && op + match_len <= fast_oend) {
            uint8_t *mend = op + match_len;
            do {
                memcpy(op, m, 8);
                op += 8;
                m += 8;
            } while (op < mend);
            op = mend;
        } else if (offset == 1u) {
            memset(op, m[0], match_len);
            op += match_len;
        } else {
            for (size_t k = 0; k < match_len; k++) {
                op[k] = m[k];
            }
            op += match_len;
        }
    }
    return (size_t)(op - dst);
}

/* S-bijective modular inverse for 32-bit signed PIE displacements in [-32M, +32M). */
__attribute__((always_inline))
static inline uint32_t pie_bcj_inv(uint32_t v, uint32_t ip) {
    uint32_t u = v + 0x02000000u;
    if (u < 0x04000000u) {
        uint32_t w = (u - ip) & 0x03FFFFFFu;
        return w - 0x02000000u;
    }
    return v;
}

/* Ultra-fast SSE2 E8/E9-only inverse BCJ (~3 GB/s) for hot/warm code regions. */
__attribute__((section(".text.hot")))
static void bcj_e8_decode(uint8_t *buf, size_t n, uint32_t ip) {
    const __m128i vE8 = _mm_set1_epi8((char)0xE8);
    const __m128i vE9 = _mm_set1_epi8((char)0xE9);
    size_t i = 0;
    while (i + 21u <= n) {
        __m128i blk = _mm_loadu_si128((const __m128i *)(buf + i));
        unsigned mask = (unsigned)_mm_movemask_epi8(
            _mm_or_si128(_mm_cmpeq_epi8(blk, vE8), _mm_cmpeq_epi8(blk, vE9)));
        if (!mask) {
            i += 16u;
            continue;
        }
        size_t base = i;
        while (mask) {
            unsigned bit = (unsigned)__builtin_ctz(mask);
            size_t pos = base + bit;
            uint32_t v;
            memcpy(&v, buf + pos + 1, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)pos + 5u);
            memcpy(buf + pos + 1, &v, 4);
            if (bit + 5u >= 16u) {
                i = pos + 5u;
                goto next_blk;
            }
            mask &= (~0u << (bit + 5u));
        }
        i = base + 16u;
    next_blk:;
    }
    while (i + 5u <= n) {
        if (buf[i] == 0xE8 || buf[i] == 0xE9) {
            uint32_t v;
            memcpy(&v, buf + i + 1, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)i + 5u);
            memcpy(buf + i + 1, &v, 4);
            i += 5u;
        } else {
            i += 1u;
        }
    }
}

/* Inverse x86-64 PIE BCJ filter: restores relative displacements for CALL/JMP
 * (E8/E9), RIP-relative LEA/MOV (48/4C 8D/8B), indirect GOT CALL/JMP (FF 15/25),
 * and RIP-relative XMM loads/stores (0F 10/28/29). SSE2-accelerated (~1 GB/s)
 * and 100% bit-identical / bijective for all inputs. */
__attribute__((section(".text.hot")))
static void bcj_x86_decode(uint8_t *buf, size_t n, uint32_t ip) {
    const __m128i vE8 = _mm_set1_epi8((char)0xE8);
    const __m128i vE9 = _mm_set1_epi8((char)0xE9);
    const __m128i v48 = _mm_set1_epi8((char)0x48);
    const __m128i v4C = _mm_set1_epi8((char)0x4C);
    const __m128i v8D = _mm_set1_epi8((char)0x8D);
    const __m128i v8B = _mm_set1_epi8((char)0x8B);
    const __m128i vFF = _mm_set1_epi8((char)0xFF);
    const __m128i v15 = _mm_set1_epi8((char)0x15);
    const __m128i v25 = _mm_set1_epi8((char)0x25);
    const __m128i v0F = _mm_set1_epi8((char)0x0F);
    const __m128i v10 = _mm_set1_epi8((char)0x10);
    const __m128i v28 = _mm_set1_epi8((char)0x28);
    const __m128i v29 = _mm_set1_epi8((char)0x29);
    const __m128i vC7 = _mm_set1_epi8((char)0xC7);
    const __m128i v05 = _mm_set1_epi8((char)0x05);

    size_t i = 0;
    while (i + 23u <= n) {
        __m128i b0 = _mm_loadu_si128((const __m128i *)(buf + i));
        __m128i b1 = _mm_loadu_si128((const __m128i *)(buf + i + 1));
        __m128i b2 = _mm_loadu_si128((const __m128i *)(buf + i + 2));
        __m128i rip = _mm_cmpeq_epi8(_mm_and_si128(b2, vC7), v05);
        __m128i m_e8 = _mm_or_si128(_mm_cmpeq_epi8(b0, vE8), _mm_cmpeq_epi8(b0, vE9));
        __m128i m_48 = _mm_and_si128(
            _mm_and_si128(
                _mm_or_si128(_mm_cmpeq_epi8(b0, v48), _mm_cmpeq_epi8(b0, v4C)),
                _mm_or_si128(_mm_cmpeq_epi8(b1, v8D), _mm_cmpeq_epi8(b1, v8B))),
            rip);
        __m128i m_ff = _mm_and_si128(
            _mm_cmpeq_epi8(b0, vFF),
            _mm_or_si128(_mm_cmpeq_epi8(b1, v15), _mm_cmpeq_epi8(b1, v25)));
        __m128i m_0f = _mm_and_si128(
            _mm_and_si128(
                _mm_cmpeq_epi8(b0, v0F),
                _mm_or_si128(
                    _mm_cmpeq_epi8(b1, v10),
                    _mm_or_si128(_mm_cmpeq_epi8(b1, v28), _mm_cmpeq_epi8(b1, v29)))),
            rip);
        unsigned mask = (unsigned)_mm_movemask_epi8(
            _mm_or_si128(_mm_or_si128(m_e8, m_48), _mm_or_si128(m_ff, m_0f)));
        if (!mask) {
            i += 16u;
            continue;
        }
        size_t base = i;
        while (mask) {
            unsigned bit = (unsigned)__builtin_ctz(mask);
            size_t pos = base + bit;
            uint8_t op = buf[pos];
            unsigned step, disp_off;
            if (op == 0xE8 || op == 0xE9) {
                step = 5u;
                disp_off = 1u;
            } else if (op == 0xFF) {
                step = 6u;
                disp_off = 2u;
            } else {
                step = 7u;
                disp_off = 3u;
            }
            uint32_t v;
            memcpy(&v, buf + pos + disp_off, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)pos + step);
            memcpy(buf + pos + disp_off, &v, 4);
            if (bit + step >= 16u) {
                i = pos + step;
                goto next_blk;
            }
            mask &= (~0u << (bit + step));
        }
        i = base + 16u;
    next_blk:;
    }
    while (i < n) {
        uint8_t op = buf[i];
        if ((op == 0xE8 || op == 0xE9) && i + 5 <= n) {
            uint32_t v;
            memcpy(&v, buf + i + 1, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)i + 5u);
            memcpy(buf + i + 1, &v, 4);
            i += 5;
        } else if ((op == 0x48 || op == 0x4C) && i + 7 <= n &&
                   (buf[i + 1] == 0x8D || buf[i + 1] == 0x8B) &&
                   (buf[i + 2] & 0xC7u) == 0x05u) {
            uint32_t v;
            memcpy(&v, buf + i + 3, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)i + 7u);
            memcpy(buf + i + 3, &v, 4);
            i += 7;
        } else if (op == 0xFF && i + 6 <= n &&
                   (buf[i + 1] == 0x15 || buf[i + 1] == 0x25)) {
            uint32_t v;
            memcpy(&v, buf + i + 2, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)i + 6u);
            memcpy(buf + i + 2, &v, 4);
            i += 6;
        } else if (op == 0x0F && i + 7 <= n &&
                   (buf[i + 1] == 0x10 || buf[i + 1] == 0x28 || buf[i + 1] == 0x29) &&
                   (buf[i + 2] & 0xC7u) == 0x05u) {
            uint32_t v;
            memcpy(&v, buf + i + 3, 4);
            v = pie_bcj_inv(v, ip + (uint32_t)i + 7u);
            memcpy(buf + i + 3, &v, 4);
            i += 7;
        } else {
            i += 1;
        }
    }
}

static _Atomic uint32_t g_dctx_epoch = 0;
static _Atomic uint32_t g_dctx_waiters = 0;

__attribute__((section(".text.hot")))
static uint32_t acquire_zstd_slot(void) {
    for (;;) {
        uint32_t ep = atomic_load_explicit(&g_dctx_epoch, memory_order_acquire);
        for (uint32_t s = 0; s < ZSTD_POOL_SLOTS; s++) {
            uint32_t expected = 0;
            if (atomic_compare_exchange_strong_explicit(
                    &g_dctx_busy[s], &expected, 1,
                    memory_order_acquire, memory_order_relaxed)) {
                if (g_dctx_slots[s] == NULL) {
                    g_dctx_slots[s] = ZSTD_initStaticDCtx(g_dctx_buf[s], sizeof(g_dctx_buf[s]));
                    if (g_dctx_slots[s] == NULL) {
                        _exit(95);
                    }
                }
                return s;
            }
        }
        atomic_fetch_add_explicit(&g_dctx_waiters, 1, memory_order_seq_cst);
        if (atomic_load_explicit(&g_dctx_epoch, memory_order_seq_cst) == ep) {
            syscall(SYS_futex, &g_dctx_epoch, FUTEX_WAIT_PRIVATE, ep, NULL, NULL, 0);
        }
        atomic_fetch_sub_explicit(&g_dctx_waiters, 1, memory_order_relaxed);
    }
}

__attribute__((section(".text.hot")))
static void release_zstd_slot(uint32_t s) {
    atomic_store_explicit(&g_dctx_busy[s], 0, memory_order_release);
    atomic_fetch_add_explicit(&g_dctx_epoch, 1, memory_order_seq_cst);
    if (atomic_load_explicit(&g_dctx_waiters, memory_order_seq_cst) > 0) {
        syscall(SYS_futex, &g_dctx_epoch, FUTEX_WAKE_PRIVATE, 0x7fffffff, NULL, NULL, 0);
    }
}

__attribute__((section(".text.hot")))
static const ZSTD_DDict *ensure_ddict(void) {
    if (g_ddict == NULL && CROFT_COLD_META.dict_size > 0) {
        spin_futex_lock(&g_ddict_lock);
        if (g_ddict == NULL) {
            const void *dict = (const void *)(g_pie_base +
                (uintptr_t)CROFT_COLD_META.blob_vaddr + CROFT_COLD_META.dict_off);
            g_ddict = ZSTD_initStaticDDict(
                g_ddict_buf, sizeof(g_ddict_buf), dict, CROFT_COLD_META.dict_size,
                ZSTD_dlm_byRef, ZSTD_dct_auto);
            if (g_ddict == NULL) {
                _exit(96);
            }
        }
        spin_futex_unlock(&g_ddict_lock);
    }
    return g_ddict;
}

__attribute__((section(".text.hot")))
static void forward_non_cold_segv(int sig, siginfo_t *si, void *ucontext) {
    if (g_has_prev_sa) {
        if ((g_prev_sa.sa_flags & SA_SIGINFO) && g_prev_sa.sa_sigaction != NULL) {
            g_prev_sa.sa_sigaction(sig, si, ucontext);
            return;
        }
        if (g_prev_sa.sa_handler != SIG_DFL && g_prev_sa.sa_handler != SIG_IGN &&
            g_prev_sa.sa_handler != NULL) {
            g_prev_sa.sa_handler(sig);
            return;
        }
    }
    struct sigaction dfl;
    memset(&dfl, 0, sizeof(dfl));
    dfl.sa_handler = SIG_DFL;
    sigaction(SIGSEGV, &dfl, NULL);
}

static _Atomic uint32_t g_prewarm_trigger = 0;
static _Atomic uint32_t g_prewarm_stop = 0;
static _Atomic uint32_t g_prewarm_chunks = 0;
static _Atomic int g_prewarm_thread_created = 0;
static _Atomic int g_atfork_registered = 0;

/* Caller must already hold exclusive ownership (`g_chunk_state[global_chunk] == 1`). */
__attribute__((section(".text.hot")))
static void materialize_chunk_claimed(
    int hit, const struct ColdRegion *r, uint32_t local_chunk, uint32_t global_chunk, int is_fault) {
    uintptr_t rstart = g_pie_base + (uintptr_t)r->vaddr;
    uintptr_t chunk_rel = (uintptr_t)local_chunk * (uintptr_t)r->chunk_size;
    uintptr_t chunk_va = rstart + chunk_rel;
    size_t raw_len = (size_t)r->chunk_size;
    if (chunk_rel + raw_len > (size_t)r->size) {
        raw_len = (size_t)r->size - chunk_rel;
    }

    const uint8_t *blob_base = (const uint8_t *)(g_pie_base + (uintptr_t)CROFT_COLD_META.blob_vaddr);
    const struct ColdChunkDesc *table =
        (const struct ColdChunkDesc *)(blob_base + CROFT_COLD_META.chunk_table_off);
    struct ColdChunkDesc desc = table[global_chunk];
    const uint8_t *src = blob_base + desc.blob_off;

    /* Map private anonymous staging buffer -> decompress -> W^X mprotect -> atomic mremap. */
    void *tmp = mmap(NULL, raw_len, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
    if (tmp == MAP_FAILED) {
        _exit(91);
    }

    if (desc.comp_size == 0) {
        memcpy(tmp, src, raw_len);
    } else if (r->flags & FLAG_LZ4) {
        size_t rc = lz4_block_decode((uint8_t *)tmp, raw_len, src, desc.comp_size);
        if (rc != raw_len) {
            _exit(99);
        }
    } else if (r->flags & FLAG_LZMA1) {
        spin_futex_lock(&g_lzma_lock);
        size_t rc = lzma1_decode_with_probs(
            (uint8_t *)tmp, raw_len, src, desc.comp_size, &g_lzma_probs);
        spin_futex_unlock(&g_lzma_lock);
        if (rc != raw_len) {
            _exit(97);
        }
    } else {
        int use_dict = (r->flags & FLAG_USE_DICT) != 0;
        const ZSTD_DDict *ddict = use_dict ? ensure_ddict() : NULL;
        uint32_t slot = acquire_zstd_slot();
        size_t rc;
        if (ddict != NULL) {
            rc = ZSTD_decompress_usingDDict(
                g_dctx_slots[slot], tmp, raw_len, src, desc.comp_size, ddict);
        } else {
            rc = ZSTD_decompressDCtx(
                g_dctx_slots[slot], tmp, raw_len, src, desc.comp_size);
        }
        release_zstd_slot(slot);
        if (ZSTD_isError(rc) || rc != raw_len) {
            _exit(92);
        }
    }

    if (r->flags & FLAG_BCJ_E8) {
        bcj_e8_decode((uint8_t *)tmp, raw_len, (uint32_t)(r->vaddr + chunk_rel));
    } else if (r->flags & FLAG_BCJ_X86) {
        bcj_x86_decode((uint8_t *)tmp, raw_len, (uint32_t)(r->vaddr + chunk_rel));
    }

    if (mprotect(tmp, raw_len, (int)r->prot) != 0) {
        _exit(93);
    }

    void *mapped = mremap(tmp, raw_len, raw_len, MREMAP_MAYMOVE | MREMAP_FIXED, (void *)chunk_va);
    if (mapped != (void *)chunk_va) {
        _exit(94);
    }

    if (is_fault) {
        atomic_fetch_add_explicit(&g_fault_chunks, 1, memory_order_relaxed);
        atomic_fetch_add_explicit(&g_fault_bytes, raw_len, memory_order_relaxed);
        atomic_fetch_add_explicit(&g_region_faults[hit], 1, memory_order_relaxed);
    } else {
        atomic_fetch_add_explicit(&g_prewarm_chunks, 1, memory_order_relaxed);
    }
    atomic_store_explicit(&g_chunk_state[global_chunk], 2u, memory_order_release);
    syscall(SYS_futex, &g_chunk_state[global_chunk], FUTEX_WAKE_PRIVATE, 0x7fffffff, NULL, NULL, 0);
}

__attribute__((section(".text.hot")))
static void prewarm_one_chunk(int hit, const struct ColdRegion *r, uint32_t lc) {
    uint32_t gc = r->first_chunk_index + lc;
    if (gc >= COLD_MAX_CHUNKS) {
        return;
    }
    if (atomic_load_explicit(&g_chunk_state[gc], memory_order_acquire) != 0u) {
        return;
    }
    uint32_t expected = 0u;
    if (atomic_compare_exchange_strong_explicit(
            &g_chunk_state[gc], &expected, 1u,
            memory_order_acquire, memory_order_relaxed)) {
        materialize_chunk_claimed(hit, r, lc, gc, 0);
    }
}

__attribute__((section(".text.hot")))
static void *cold_prewarm_worker(void *arg) {
    (void)arg;
    /* Sleep until the first fault into a FLAG_PREWARM_TRIGGER region (so pure
     * CLI queries never wake this thread or decompress anything extra). */
    while (atomic_load_explicit(&g_prewarm_trigger, memory_order_acquire) == 0u) {
        if (atomic_load_explicit(&g_prewarm_stop, memory_order_acquire) != 0u) {
            return NULL;
        }
        syscall(SYS_futex, &g_prewarm_trigger, FUTEX_WAIT_PRIVATE, 0, NULL, NULL, 0);
    }

    uint32_t nreg = CROFT_COLD_META.num_regions;
    if (nreg > COLD_MAX_REGIONS) {
        nreg = COLD_MAX_REGIONS;
    }

    /* Prewarm chunk 0 of the first executable region (boot prefix, ~0.4 ms)
     * BEFORE WARM_RO (~0.35 ms) and remaining executable chunks (~1.8 ms), so
     * main() and early background threads at t=0.5 ms never stall on chunk 0. */
    for (uint32_t i = 0; i < nreg; i++) {
        const struct ColdRegion r = CROFT_COLD_META.regions[i];
        if ((r.flags & FLAG_PREWARM) != 0u && (r.prot & PROT_EXEC) != 0 && r.num_chunks > 0) {
            if (atomic_load_explicit(&g_prewarm_stop, memory_order_acquire) != 0u) {
                return NULL;
            }
            prewarm_one_chunk((int)i, &r, 0);
            break;
        }
    }
    for (int pass = 0; pass < 2; pass++) {
        for (uint32_t i = 0; i < nreg; i++) {
            const struct ColdRegion r = CROFT_COLD_META.regions[i];
            if ((r.flags & FLAG_PREWARM) == 0u) {
                continue;
            }
            int is_exec = (r.prot & PROT_EXEC) != 0;
            if ((pass == 0 && is_exec) || (pass == 1 && !is_exec)) {
                continue;
            }
            for (uint32_t lc = 0; lc < r.num_chunks; lc++) {
                if (atomic_load_explicit(&g_prewarm_stop, memory_order_acquire) != 0u) {
                    return NULL;
                }
                prewarm_one_chunk((int)i, &r, lc);
            }
        }
    }
    return NULL;
}

/* `cold_prewarm_worker` and `cold_segv_handler` never touch libc heap or mutexes
 * (only static BSS + atomic `mremap` syscalls, which serialize with `fork()` on
 * the kernel's `mmap_write_lock`). Therefore the parent never needs to stall at
 * `fork()`; in the single-threaded child we simply clear any in-flight chunk
 * claims and static decoder locks so the child can safely fault any chunk before
 * `execve()` without ever deadlocking on a vanished parent thread. */
__attribute__((section(".text.hot")))
static void prewarm_atfork_child(void) {
    atomic_store_explicit(&g_prewarm_thread_created, 0, memory_order_relaxed);
    atomic_store_explicit(&g_prewarm_trigger, 0u, memory_order_relaxed);
    atomic_store_explicit(&g_ddict_lock, 0u, memory_order_relaxed);
    g_ddict = NULL;
    atomic_store_explicit(&g_lzma_lock, 0u, memory_order_relaxed);
    atomic_store_explicit(&g_dctx_waiters, 0u, memory_order_relaxed);
    for (uint32_t s = 0; s < ZSTD_POOL_SLOTS; s++) {
        atomic_store_explicit(&g_dctx_busy[s], 0u, memory_order_relaxed);
        g_dctx_slots[s] = NULL;
    }
    uint32_t nch = CROFT_COLD_META.total_chunks;
    if (nch > COLD_MAX_CHUNKS) {
        nch = COLD_MAX_CHUNKS;
    }
    for (uint32_t c = 0; c < nch; c++) {
        if (atomic_load_explicit(&g_chunk_state[c], memory_order_relaxed) == 1u) {
            atomic_store_explicit(&g_chunk_state[c], 0u, memory_order_relaxed);
        }
    }
}

__attribute__((section(".text.hot")))
static void cold_segv_handler(int sig, siginfo_t *si, void *ucontext) {
    uintptr_t addr = (uintptr_t)si->si_addr;
    uint32_t nreg = CROFT_COLD_META.num_regions;
    if (nreg > COLD_MAX_REGIONS) {
        nreg = COLD_MAX_REGIONS;
    }

    int hit = -1;
    for (uint32_t i = 0; i < nreg; i++) {
        uintptr_t rstart = g_pie_base + (uintptr_t)CROFT_COLD_META.regions[i].vaddr;
        uintptr_t rend = rstart + (uintptr_t)CROFT_COLD_META.regions[i].size;
        if (addr >= rstart && addr < rend) {
            hit = (int)i;
            break;
        }
    }
    if (hit < 0) {
        forward_non_cold_segv(sig, si, ucontext);
        return;
    }

    const struct ColdRegion r = CROFT_COLD_META.regions[hit];
    uintptr_t rstart = g_pie_base + (uintptr_t)r.vaddr;
    uint32_t local_chunk = (uint32_t)((addr - rstart) / (uintptr_t)r.chunk_size);
    uint32_t global_chunk = r.first_chunk_index + local_chunk;
    if (local_chunk >= r.num_chunks || global_chunk >= COLD_MAX_CHUNKS) {
        _exit(90);
    }

    /* Async-signal-safe futex wake of background prewarmer on first warm-text fault. */
    if ((r.flags & FLAG_PREWARM_TRIGGER) != 0u &&
        atomic_load_explicit(&g_prewarm_trigger, memory_order_relaxed) == 0u) {
        if (atomic_exchange_explicit(&g_prewarm_trigger, 1u, memory_order_release) == 0u) {
            syscall(SYS_futex, &g_prewarm_trigger, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
        }
    }

    /* Lock-free fast path when another thread just finished mapping this chunk.
     * Track last ready addr per-thread so genuine faults (e.g., write to rodata)
     * forward instead of looping forever. */
    static __thread uintptr_t tls_last_ready_addr = 0;
    if (atomic_load_explicit(&g_chunk_state[global_chunk], memory_order_acquire) == 2u) {
        if (tls_last_ready_addr == addr) {
            tls_last_ready_addr = 0;
            forward_non_cold_segv(sig, si, ucontext);
            return;
        }
        tls_last_ready_addr = addr;
        return;
    }
    tls_last_ready_addr = 0;

    /* Per-chunk ownership claim: threads faulting on DIFFERENT chunks run
     * 100% in parallel across CPU cores with zero global lock contention! */
    for (;;) {
        uint32_t expected = 0u;
        if (atomic_compare_exchange_strong_explicit(
                &g_chunk_state[global_chunk], &expected, 1u,
                memory_order_acquire, memory_order_acquire)) {
            break;
        }
        if (expected == 2u) {
            return;
        }
        syscall(SYS_futex, &g_chunk_state[global_chunk], FUTEX_WAIT_PRIVATE, 1, NULL, NULL, 0);
    }

    materialize_chunk_claimed(hit, &r, local_chunk, global_chunk, 1);
}

__attribute__((destructor, section(".text.hot")))
static void croft_cold_pager_dtor(void) {
    if (CROFT_COLD_META.num_regions == 0) {
        return;
    }
    atomic_store_explicit(&g_prewarm_stop, 1u, memory_order_release);
    syscall(SYS_futex, &g_prewarm_trigger, FUTEX_WAKE_PRIVATE, 0x7fffffff, NULL, NULL, 0);
    const char *dbg = getenv("CROFT_PAGER_STATS");
    if (dbg != NULL && dbg[0] == '1') {
        fprintf(stderr, "[cold_pager] faults=%u prewarm=%u bytes=%llu (r0=%u r1=%u r2=%u r3=%u r4=%u r5=%u r6=%u r7=%u)\n",
                atomic_load_explicit(&g_fault_chunks, memory_order_relaxed),
                atomic_load_explicit(&g_prewarm_chunks, memory_order_relaxed),
                (unsigned long long)atomic_load_explicit(&g_fault_bytes, memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[0], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[1], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[2], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[3], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[4], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[5], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[6], memory_order_relaxed),
                atomic_load_explicit(&g_region_faults[7], memory_order_relaxed));
    }
}

__attribute__((constructor(101), section(".text.hot")))
static void croft_cold_pager_ctor(void) {
    g_pie_base = (uintptr_t)__ehdr_start;
    uint32_t nreg = CROFT_COLD_META.num_regions;
    if (nreg == 0) {
        return;
    }
    if (nreg > COLD_MAX_REGIONS) {
        nreg = COLD_MAX_REGIONS;
    }
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = cold_segv_handler;
    sa.sa_flags = SA_SIGINFO;
    if (sigaction(SIGSEGV, &sa, &g_prev_sa) == 0) {
        g_has_prev_sa = 1;
    }
    /* Linux binfmt_elf maps p_filesz=0 PT_LOAD reservations as rw-p zero pages;
     * lock every cold region to PROT_NONE so data/rodata reads also fault into
     * cold_segv_handler before any code reads them. */
    for (uint32_t i = 0; i < nreg; i++) {
        uintptr_t rstart = g_pie_base + (uintptr_t)CROFT_COLD_META.regions[i].vaddr;
        if (mprotect((void *)rstart, (size_t)CROFT_COLD_META.regions[i].size, PROT_NONE) != 0) {
            _exit(98);
        }
    }
}

/* Called at the start of Rust `main()` AFTER `std::rt::lang_start_internal`
 * installs Rust's stack-overflow SIGSEGV handler, so our handler runs first
 * for cold ELF regions and forwards all other SIGSEGVs to Rust's handler. */
__attribute__((section(".text.hot")))
void croft_cold_pager_reinstall(void) {
    if (CROFT_COLD_META.num_regions == 0) {
        return;
    }
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = cold_segv_handler;
    sa.sa_flags = SA_SIGINFO;
    struct sigaction prev;
    if (sigaction(SIGSEGV, &sa, &prev) == 0) {
        if (!(prev.sa_flags & SA_SIGINFO) || prev.sa_sigaction != cold_segv_handler) {
            g_prev_sa = prev;
            g_has_prev_sa = 1;
        }
    }
    if (atomic_exchange_explicit(&g_atfork_registered, 1, memory_order_acq_rel) == 0) {
        pthread_atfork(NULL, NULL, prewarm_atfork_child);
    }
}

/* Called at the entry of TUI mode in `Cli::run()` (never on fast CLI queries).
 * Spawns a single detached worker thread on another CPU core to pre-decompress
 * FLAG_PREWARM regions (WARM_RO + FAST_TEXT + optional WARM_TEXT) in parallel
 * with TUI startup. */
__attribute__((section(".text.hot")))
void croft_cold_pager_trigger_prewarm(void) {
    uint32_t nreg = CROFT_COLD_META.num_regions;
    if (nreg == 0) {
        return;
    }
    if (nreg > COLD_MAX_REGIONS) {
        nreg = COLD_MAX_REGIONS;
    }
    int want_prewarm = 0;
    for (uint32_t i = 0; i < nreg; i++) {
        if (CROFT_COLD_META.regions[i].flags & FLAG_PREWARM) {
            want_prewarm = 1;
            break;
        }
    }
    const char *no_pw = getenv("CROFT_NO_PREWARM");
    if (!want_prewarm || (no_pw != NULL && no_pw[0] == '1')) {
        return;
    }
    if (atomic_exchange_explicit(&g_prewarm_thread_created, 1, memory_order_acq_rel) != 0) {
        return;
    }
    atomic_store_explicit(&g_prewarm_trigger, 1u, memory_order_release);
    if (atomic_exchange_explicit(&g_atfork_registered, 1, memory_order_acq_rel) == 0) {
        pthread_atfork(NULL, NULL, prewarm_atfork_child);
    }
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) == 0) {
        pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
        pthread_attr_setstacksize(&attr, 131072u);
        pthread_t tid;
        if (pthread_create(&tid, &attr, cold_prewarm_worker, NULL) != 0) {
            atomic_store_explicit(&g_prewarm_thread_created, 0, memory_order_release);
        }
        pthread_attr_destroy(&attr);
    }
}

#else

void croft_cold_pager_reinstall(void) {}
void croft_cold_pager_trigger_prewarm(void) {}

#endif
