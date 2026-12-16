#ifndef CB_DATA_H
#define CB_DATA_H

#include <stdint.h>

#define CB_DATA_ABI_VERSION 1u
#define CB_DATA_MAX_SLICE_MAP_BYTES (2ull * 1024ull * 1024ull * 1024ull)
#define CB_DATA_MAX_INGEST_BYTES    (64ull * 1024ull * 1024ull * 1024ull)
#define CB_DATA_MAX_PATH_BYTES      32768ull

/* cb_data_open_blob_path flags */
#define CB_DATA_OPEN_DEFAULT        0u
#define CB_DATA_OPEN_PREVIEW        0x00000001u /* 按 preview_thumb_hash 只读打开 previews/<xx>/<hash>.webp 派生缩略图 */

typedef int32_t CbDataStatus;
#define CB_DATA_OK                      0
#define CB_DATA_E_INVALID_ARGUMENT      1
#define CB_DATA_E_INVALID_INSTANCE      2
#define CB_DATA_E_NOT_READY             3
#define CB_DATA_E_NOT_FOUND             4
#define CB_DATA_E_SHUTDOWN              5
#define CB_DATA_E_BUSY                  6
#define CB_DATA_E_TOO_LARGE             7
#define CB_DATA_E_INVALID_LEASE         8
#define CB_DATA_E_IO                    9
#define CB_DATA_E_INTERNAL              10
#define CB_DATA_E_UNSUPPORTED           11
#define CB_DATA_E_SLICE_TOO_LARGE       12

typedef struct CbBlobReceipt {
    uint64_t lease_id;          /* 摄入租约；仅当返回 CB_DATA_OK 时有效 */
    uint8_t  blake3[32];        /* 32-byte BLAKE3 Root Hash（原始字节，不是 hex） */
    uint64_t size_bytes;
    uint8_t  durable;           /* 1 = 已 fsync；0 = 完成提交但 fsync 在后台 */
    uint8_t  reserved[7];       /* 必须为 0 */
} CbBlobReceipt;

typedef struct CbBlobLease {
    uint64_t lease_id;
    const char *path_utf8;      /* UTF-8 本地路径；在 release 前有效；NUL 结尾，path_len 不含 NUL */
    uint64_t path_len;
    uint64_t size_bytes;
    uint32_t flags;             /* 保留；当前恒 0 */
    uint32_t reserved;          /* 保留；当前恒 0 */
} CbBlobLease;

typedef struct CbSlice {
    const uint8_t *ptr;         /* 由 Core 持有；在对应 lease 释放前有效；只读 */
    uint64_t len;
} CbSlice;

/* ingest_* / read_slice 的 flags 当前必须为 0；open_blob_path 只允许 CB_DATA_OPEN_DEFAULT 或 CB_DATA_OPEN_PREVIEW。out 不可为 NULL。 */

int32_t cb_data_ingest_bytes(
    uint64_t instance_id,
    const uint8_t *data,        /* len=0 时可为 NULL；调用期间必须保持有效 */
    uint64_t len,
    uint32_t flags,
    CbBlobReceipt *out);

int32_t cb_data_ingest_file(
    uint64_t instance_id,
    const char *path_utf8,      /* 绝对路径；path_len 字节；不要求 NUL 结尾 */
    uint64_t path_len,
    uint32_t flags,
    CbBlobReceipt *out);

int32_t cb_data_open_blob_path(
    uint64_t instance_id,
    const uint8_t *blake3,      /* 32-byte 原始 Root Hash */
    uint32_t flags,
    CbBlobLease *out);

int32_t cb_data_read_slice(
    uint64_t instance_id,
    uint64_t lease_id,          /* 必须来自 cb_data_open_blob_path */
    uint64_t offset,
    uint64_t len,
    CbSlice *out);

int32_t cb_data_release_lease(
    uint64_t instance_id,
    uint64_t lease_id);         /* 幂等；无效/已释放的 lease 返回 CB_DATA_OK */

#endif /* CB_DATA_H */
