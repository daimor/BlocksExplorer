# IRIS / Caché database block format

The parts of the `IRIS.DAT` / `CACHE.DAT` layout that `blocksmap` uses to tell which global owns each block.
This is not InterSystems documentation; the on-disk format is internal and may change between versions.
The values below hold for IRIS 2026.1.

All integers are little-endian. Block numbers are **1-based**: block `N` starts at file offset
`(N - 1) * block size`. This is the numbering used by `View N`, `^REPAIR` and every pointer stored in a block.

## File layout

| Block | Content |
|-------|---------|
| 1 | label (file offset 0) |
| 2 | allocation map, type 16 (more map blocks follow later in the file) |
| 3 | global catalog, type 9 |

Label fields:

| Offset | Size | Meaning |
|--------|------|---------|
| `0x44c` | 4 | block size code, see below |
| `0x458` | 4 | total number of blocks |

### Block size

`block size = 2048 << code`: 2 = 8 KB (the default), 3 = 16 KB, 4 = 32 KB, 5 = 64 KB. Nothing else in the label
or in the blocks depends on the block size: the header, the block types and the node encodings are identical, and
the block count at `0x458` counts blocks of that size.

IRIS only creates databases with a non-default block size when both of these are set in `iris.cpf`:

```
[config]
globals=0,0,512,128,64,64      ; global buffers in MB for 2, 4, 8, 16, 32, 64 KB blocks

[Startup]
DBSizesAllowed=8192,16384,32768,65536
```

Then `##class(SYS.Database).CreateDatabase(dir, sizeMB, blockSize)` works. Without `DBSizesAllowed` it fails with
`ERROR #355: Database creation with 16 KB block size is not allowed`, even when the buffers are configured.

## Blocks

### Header (28 bytes)

| Offset | Size | Meaning |
|--------|------|---------|
| 0 | 4 | bytes in use after the header |
| 4 | 1 | block type |
| 5 | 1 | collation (5 = standard) |
| 8 | 4 | right link: next block of the same level, 0 at the end |

The rest of the header is zero. The nodes of a block are packed from offset 28 up to `value + 28`; whatever
follows in the block is stale data. Fill is `(value + 28) / block size`; big string blocks count as 100%.

### Types

| Type | Meaning |
|------|---------|
| 9 | global catalog |
| 66 | top pointer block, children are pointer blocks |
| 6 | bottom pointer block, children are data blocks |
| 70 | top and bottom pointer block in one, children are data blocks |
| 2 | pointer block of a large global (treated like 66) |
| 8 | data block |
| 24 | big string block |
| 16 | allocation map |

## Trees

A global is a B-tree. Every **level** is a chain of blocks connected by right links, in key order. The catalog
is the root of everything: each node is a global name plus the block number of its root.

```
catalog (type 9) -- one node per global
  └─ 66  ─ 66 ─ 66 ...       top level, chained by right links
       └─ 6 ─ 6 ─ 6 ...      bottom pointer level
            └─ 8 ─ 8 ─ 8     data level
                 └─ 24       big strings, listed by data nodes
```

The right links are exact: for consecutive nodes of a pointer block, the child of node *k* links to the child of
node *k + 1*, and the last child of one pointer block links to the first child of the next. A whole level can
therefore be enumerated by following links from its first block, so only the first child of each level has to be
read from a pointer.

### Catalog

The catalog is not limited to block 3. With many globals it continues in further type-9 blocks chained by right
links (4,000 small globals took 11 catalog blocks: 3 → 996 → 1741 → ...). All of them have to be followed to
find every global.

## Nodes

Every node starts with a 32-bit header `h`, followed by key bytes, padding and a value. Node length is always a
multiple of 4. `lp` in the header is *length + padding* (padding is 0–3): `length = lp & ~3`, `padding = lp & 3`.

Keys are prefix-compressed: `ccc` is the number of leading bytes shared with the previous key in the same block,
and only the remaining `sub` bytes are stored. Global names in the catalog are plain ASCII; subscripts in pointer
and data nodes use an internal encoding that is not needed to find block ownership.

### Wide form

Used by catalog nodes, data nodes, and pointer nodes with bit 31 set.

```
 31 30         22 21         13 12              0
┌──┬─────────────┬─────────────┬─────────────────┐
│ F│  sub (9)    │  ccc (9)    │   lp (13)       │
└──┴─────────────┴─────────────┴─────────────────┘
```

* **Catalog node** (F = 0): the key is the global name. The last 4 bytes of the node are the root block.
* **Pointer node** (F = 1): the child pointer is stored in the last `len - 4 - sub - pad` bytes of the node and is
  the whole block number. Trailers of 1 and 2 bytes occur in practice.
* **Data node**: F = 1 marks a node whose value is not plain text. Such a value starts, after the key and
  padding, with a tag byte. Tag **6** introduces a big string: a 4-byte length, then one 4-byte block number per
  big string block. Every type-24 block is referenced exactly once this way.

### Compact form

Pointer nodes with bit 31 clear.

```
 31 30 29        18 17       12 11        6 5        0
┌──┬──┬────────────┬───────────┬───────────┬──────────┐
│ ?│ ?│ ptr low(12)│  sub (6)  │  ccc (6)  │  lp (6)  │
└──┴──┴────────────┴───────────┴───────────┴──────────┘
```

Only the **low 12 bits** of the child block number are stored. Bits 30 and 31 are not part of the number; bit 30
is occasionally set and its meaning is unknown. The high bits are not stored anywhere in the block, so the same
low bits can belong to `0x0DB1`, `0x1DB1`, `0x2DB1` or `0x3DB1`.

The full number is recovered like this:

1. every child except the first of a level is the right link of the previous child;
2. the first child of the level is one of `low + k * 4096`. It is the candidate that has the right type (data
   under types 6 and 70), is **not** the target of any right link (it starts its level) and whose first key
   starts with the same bytes as the pointer node's key.

## Free space and reclaimable space

* A block is free when no tree owns it and it is not the label, an allocation map block or a catalog block.
* Free blocks after the last used block are what a truncate could return; free blocks before it are reused by
  new data.
* The unused part of a block is `block size - (value + 28)`; big string blocks are always full.
