/* Browser-compatible stubs for WASI snapshot_preview1 symbols used by
 * wasi-sdk's libc.a / libc++.a / libc++abi.a when linking Luau into a pure
 * `wasm32-unknown-unknown` binary. Linking this object BEFORE `libc.a`
 * prevents `wasm-ld` from pulling `__wasilibc_real.c.obj`, eliminating all
 * external `wasi_snapshot_preview1` host imports from the final `.wasm`. */

#include <stddef.h>
#include <stdint.h>
#include <wasi/api.h>

/* Optional weak hook implemented in Rust (using browser performance.now / Date.now). */
__attribute__((weak)) uint64_t rustudio_wasi_clock_ns(uint32_t clock_id) {
    (void)clock_id;
    static uint64_t fake_ns = 1700000000000000000ULL;
    fake_ns += 1000ULL;
    return fake_ns;
}

__wasi_errno_t __wasi_args_get(uint8_t **argv, uint8_t *argv_buf) {
    (void)argv; (void)argv_buf;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_args_sizes_get(__wasi_size_t *retptr0, __wasi_size_t *retptr1) {
    if (retptr0) *retptr0 = 0;
    if (retptr1) *retptr1 = 0;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_environ_get(uint8_t **environ, uint8_t *environ_buf) {
    (void)environ; (void)environ_buf;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_environ_sizes_get(__wasi_size_t *retptr0, __wasi_size_t *retptr1) {
    if (retptr0) *retptr0 = 0;
    if (retptr1) *retptr1 = 0;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_clock_res_get(__wasi_clockid_t id, __wasi_timestamp_t *retptr0) {
    (void)id;
    if (retptr0) *retptr0 = 1000000ULL;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_clock_time_get(
    __wasi_clockid_t id,
    __wasi_timestamp_t precision,
    __wasi_timestamp_t *retptr0
) {
    (void)precision;
    if (retptr0) *retptr0 = rustudio_wasi_clock_ns((uint32_t)id);
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_fd_advise(__wasi_fd_t fd, __wasi_filesize_t offset, __wasi_filesize_t len, __wasi_advice_t advice) {
    (void)fd; (void)offset; (void)len; (void)advice;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_allocate(__wasi_fd_t fd, __wasi_filesize_t offset, __wasi_filesize_t len) {
    (void)fd; (void)offset; (void)len;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_close(__wasi_fd_t fd) {
    (void)fd;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_fd_datasync(__wasi_fd_t fd) {
    (void)fd;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_fd_fdstat_get(__wasi_fd_t fd, __wasi_fdstat_t *retptr0) {
    if (fd <= 2 && retptr0) {
        retptr0->fs_filetype = __WASI_FILETYPE_CHARACTER_DEVICE;
        retptr0->fs_flags = 0;
        retptr0->fs_rights_base = ~0ULL;
        retptr0->fs_rights_inheriting = ~0ULL;
        return __WASI_ERRNO_SUCCESS;
    }
    return __WASI_ERRNO_BADF;
}

__wasi_errno_t __wasi_fd_fdstat_set_flags(__wasi_fd_t fd, __wasi_fdflags_t flags) {
    (void)fd; (void)flags;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_fdstat_set_rights(__wasi_fd_t fd, __wasi_rights_t base, __wasi_rights_t inh) {
    (void)fd; (void)base; (void)inh;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_filestat_get(__wasi_fd_t fd, __wasi_filestat_t *retptr0) {
    (void)fd; (void)retptr0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_filestat_set_size(__wasi_fd_t fd, __wasi_filesize_t size) {
    (void)fd; (void)size;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_filestat_set_times(__wasi_fd_t fd, __wasi_timestamp_t atim, __wasi_timestamp_t mtim, __wasi_fstflags_t flags) {
    (void)fd; (void)atim; (void)mtim; (void)flags;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_pread(__wasi_fd_t fd, const __wasi_iovec_t *iovs, size_t iovs_len, __wasi_filesize_t offset, __wasi_size_t *retptr0) {
    (void)fd; (void)iovs; (void)iovs_len; (void)offset;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_prestat_get(__wasi_fd_t fd, __wasi_prestat_t *retptr0) {
    (void)fd; (void)retptr0;
    return __WASI_ERRNO_BADF;
}

__wasi_errno_t __wasi_fd_prestat_dir_name(__wasi_fd_t fd, uint8_t *path, __wasi_size_t path_len) {
    (void)fd; (void)path; (void)path_len;
    return __WASI_ERRNO_BADF;
}

__wasi_errno_t __wasi_fd_pwrite(__wasi_fd_t fd, const __wasi_ciovec_t *iovs, size_t iovs_len, __wasi_filesize_t offset, __wasi_size_t *retptr0) {
    (void)fd; (void)iovs; (void)iovs_len; (void)offset;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_read(__wasi_fd_t fd, const __wasi_iovec_t *iovs, size_t iovs_len, __wasi_size_t *retptr0) {
    (void)fd; (void)iovs; (void)iovs_len;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_fd_readdir(__wasi_fd_t fd, uint8_t *buf, __wasi_size_t buf_len, __wasi_dircookie_t cookie, __wasi_size_t *retptr0) {
    (void)fd; (void)buf; (void)buf_len; (void)cookie;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_renumber(__wasi_fd_t fd, __wasi_fd_t to) {
    (void)fd; (void)to;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_fd_seek(__wasi_fd_t fd, __wasi_filedelta_t offset, __wasi_whence_t whence, __wasi_filesize_t *retptr0) {
    (void)fd; (void)offset; (void)whence;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_SPIPE;
}

__wasi_errno_t __wasi_fd_sync(__wasi_fd_t fd) {
    (void)fd;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_fd_tell(__wasi_fd_t fd, __wasi_filesize_t *retptr0) {
    (void)fd;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_SPIPE;
}

__wasi_errno_t __wasi_fd_write(__wasi_fd_t fd, const __wasi_ciovec_t *iovs, size_t iovs_len, __wasi_size_t *retptr0) {
    (void)fd;
    __wasi_size_t total = 0;
    for (size_t i = 0; i < iovs_len; ++i) {
        total += iovs[i].buf_len;
    }
    if (retptr0) *retptr0 = total;
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_path_create_directory(__wasi_fd_t fd, const char *path) {
    (void)fd; (void)path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_filestat_get(__wasi_fd_t fd, __wasi_lookupflags_t flags, const char *path, __wasi_filestat_t *retptr0) {
    (void)fd; (void)flags; (void)path; (void)retptr0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_filestat_set_times(__wasi_fd_t fd, __wasi_lookupflags_t flags, const char *path, __wasi_timestamp_t atim, __wasi_timestamp_t mtim, __wasi_fstflags_t fst_flags) {
    (void)fd; (void)flags; (void)path; (void)atim; (void)mtim; (void)fst_flags;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_link(__wasi_fd_t old_fd, __wasi_lookupflags_t old_flags, const char *old_path, __wasi_fd_t new_fd, const char *new_path) {
    (void)old_fd; (void)old_flags; (void)old_path; (void)new_fd; (void)new_path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_open(__wasi_fd_t fd, __wasi_lookupflags_t dirflags, const char *path, __wasi_oflags_t oflags, __wasi_rights_t base, __wasi_rights_t inh, __wasi_fdflags_t fdflags, __wasi_fd_t *retptr0) {
    (void)fd; (void)dirflags; (void)path; (void)oflags; (void)base; (void)inh; (void)fdflags; (void)retptr0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_readlink(__wasi_fd_t fd, const char *path, uint8_t *buf, __wasi_size_t buf_len, __wasi_size_t *retptr0) {
    (void)fd; (void)path; (void)buf; (void)buf_len;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_remove_directory(__wasi_fd_t fd, const char *path) {
    (void)fd; (void)path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_rename(__wasi_fd_t fd, const char *old_path, __wasi_fd_t new_fd, const char *new_path) {
    (void)fd; (void)old_path; (void)new_fd; (void)new_path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_symlink(const char *old_path, __wasi_fd_t fd, const char *new_path) {
    (void)old_path; (void)fd; (void)new_path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_path_unlink_file(__wasi_fd_t fd, const char *path) {
    (void)fd; (void)path;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_poll_oneoff(const __wasi_subscription_t *in, __wasi_event_t *out, __wasi_size_t nsubscriptions, __wasi_size_t *retptr0) {
    (void)in; (void)out; (void)nsubscriptions;
    if (retptr0) *retptr0 = 0;
    return __WASI_ERRNO_NOSYS;
}

_Noreturn void __wasi_proc_exit(__wasi_exitcode_t rval) {
    (void)rval;
    __builtin_trap();
}

__wasi_errno_t __wasi_sched_yield(void) {
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_random_get(uint8_t *buf, __wasi_size_t buf_len) {
    static uint64_t state = 0x9e3779b97f4a7c15ULL;
    state ^= rustudio_wasi_clock_ns(0);
    for (__wasi_size_t i = 0; i < buf_len; ++i) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        buf[i] = (uint8_t)((state * 0x2545F4914F6CDD1DULL) >> 56);
    }
    return __WASI_ERRNO_SUCCESS;
}

__wasi_errno_t __wasi_sock_accept(__wasi_fd_t fd, __wasi_fdflags_t flags, __wasi_fd_t *retptr0) {
    (void)fd; (void)flags; (void)retptr0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_sock_recv(__wasi_fd_t fd, const __wasi_iovec_t *ri_data, size_t ri_data_len, __wasi_riflags_t ri_flags, __wasi_size_t *retptr0, __wasi_roflags_t *retptr1) {
    (void)fd; (void)ri_data; (void)ri_data_len; (void)ri_flags; (void)retptr0; (void)retptr1;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_sock_send(__wasi_fd_t fd, const __wasi_ciovec_t *si_data, size_t si_data_len, __wasi_siflags_t si_flags, __wasi_size_t *retptr0) {
    (void)fd; (void)si_data; (void)si_data_len; (void)si_flags; (void)retptr0;
    return __WASI_ERRNO_NOSYS;
}

__wasi_errno_t __wasi_sock_shutdown(__wasi_fd_t fd, __wasi_sdflags_t how) {
    (void)fd; (void)how;
    return __WASI_ERRNO_NOSYS;
}
