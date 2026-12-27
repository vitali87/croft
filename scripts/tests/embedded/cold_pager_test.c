// Linux x86-64. Include the shipped decoder so the test can exercise its
// internal page table without rewriting or executing a packed binary.
#include "cold_pager.c"
#include <assert.h>
#include <stddef.h>

enum { PAGE = 4096, COUNT = 5 };

static size_t read_vector(const char *path, uint8_t *buf, size_t size) {
    FILE *fp = fopen(path, "rb");
    assert(fp);
    size_t n = fread(buf, 1, size, fp);
    assert(n > 0 && fgetc(fp) == EOF && !ferror(fp));
    fclose(fp);
    return n;
}

static void check_filters(void) {
    uint8_t expected[PAGE], encoded[PAGE];
    size_t n = read_vector("raw", expected, PAGE);
    assert(read_vector("pie", encoded, PAGE) == n);
    bcj_x86_decode(encoded, n, PAGE);
    assert(memcmp(encoded, expected, n) == 0);
    assert(read_vector("e8", encoded, PAGE) == n);
    bcj_e8_decode(encoded, n, PAGE);
    assert(memcmp(encoded, expected, n) == 0);
}

int main(void) {
    check_filters();
    static struct {
        struct ColdChunkDesc table[COUNT];
        uint8_t bytes[COUNT][PAGE];
    } blob;
    uint8_t *expected = blob.bytes[0], unpacked[PAGE];
    assert(read_vector("page", expected, PAGE) == PAGE);
    size_t lzma = read_vector("lzma1", blob.bytes[1], PAGE);
    size_t lz4 = read_vector("lz4", blob.bytes[2], PAGE);
    size_t zstd = ZSTD_compress(blob.bytes[3], PAGE, expected, PAGE, 3);
    assert(!ZSTD_isError(zstd));
    assert(croft_zstd_decompress(unpacked, PAGE, blob.bytes[3], zstd) == PAGE);
    assert(memcmp(expected, unpacked, PAGE) == 0);
    assert(croft_lzma1_decompress(unpacked, PAGE, blob.bytes[1], lzma) == PAGE);
    assert(memcmp(expected, unpacked, PAGE) == 0);
    assert(croft_lzma1_decompress(unpacked, PAGE, blob.bytes[1], 2) == (size_t)-1);
    assert(croft_zstd_decompress(unpacked, PAGE, blob.bytes[3], 2) == (size_t)-1);
    memcpy(blob.bytes[4], blob.bytes[3], zstd);

    // Reserve our own data pages. The first four load on demand, the
    // last is filled by the prewarm worker. No page is executable.
    uint8_t *pages = mmap(NULL, COUNT * PAGE, PROT_READ | PROT_WRITE,
                          MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(pages != MAP_FAILED);
    uint32_t flags[] = {0, FLAG_LZMA1, FLAG_LZ4, FLAG_USE_DICT, FLAG_PREWARM};
    uint32_t sizes[] = {0, lzma, lz4, zstd, zstd};
    CROFT_COLD_META.blob_vaddr = (uintptr_t)&blob - g_pie_base;
    CROFT_COLD_META.chunk_table_off = 0;
    CROFT_COLD_META.dict_off = sizeof(blob.table);
    CROFT_COLD_META.dict_size = 256;
    CROFT_COLD_META.total_chunks = CROFT_COLD_META.num_regions = COUNT;
    for (int i = 0; i < COUNT; i++) {
        blob.table[i].blob_off = sizeof(blob.table) + i * PAGE;
        blob.table[i].comp_size = sizes[i];
        CROFT_COLD_META.regions[i] = (struct ColdRegion){
            .vaddr = (uintptr_t)(pages + i * PAGE) - g_pie_base,
            .size = PAGE, .chunk_size = PAGE, .prot = PROT_READ,
            .flags = flags[i], .first_chunk_index = i, .num_chunks = 1,
        };
    }
    croft_cold_pager_ctor();
    croft_cold_pager_reinstall();
    for (int i = 0; i < COUNT - 1; i++)
        assert(memcmp(pages + i * PAGE, expected, PAGE) == 0);
    assert(g_fault_chunks == COUNT - 1);
    croft_cold_pager_trigger_prewarm();
    for (int i = 0; i < 5000 && g_chunk_state[COUNT - 1] != 2; i++)
        usleep(1000);
    assert(g_prewarm_chunks == 1);
    assert(memcmp(pages + (COUNT - 1) * PAGE, expected, PAGE) == 0);
    assert(g_fault_chunks == COUNT - 1);
    assert(munmap(pages, COUNT * PAGE) == 0);
    return 0;
}
