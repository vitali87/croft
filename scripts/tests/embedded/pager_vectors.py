"""Use the shipping packer to build data pages for cold_pager_test.c."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from pack_cold_elf import bcj_encode, compress_chunk

out = Path(sys.argv[1])
# Exercise long repeated sequences, short runs, literals and the two
# relocation filters. The pager test only reads data from these pages.
sample = Path("crates/croft-software-ts-pack/src/cold_pager.c").read_bytes()
data = (b"abcd" * 200 + bytes(range(256)) * 2 + sample)[:4096]
(out / "page").write_bytes(data)
for codec in ("lzma1", "lz4"):
    packed = compress_chunk((data, codec, None, 3, (3, 0, 2), 6, 9))
    assert packed
    (out / codec).write_bytes(packed)
records = bytes.fromhex("e801000000 e902000000 488d0503000000 0f8404000000 ff1505000000")
raw = bytes(32) + records * 20 + bytes(16) + records[:10]
(out / "raw").write_bytes(raw)
for mode in ("pie", "e8"):
    (out / mode).write_bytes(bcj_encode(raw, 4096, mode))
