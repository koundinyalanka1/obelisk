#ifndef OBELISK_TEST_VFS_PROBE_H
#define OBELISK_TEST_VFS_PROBE_H

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#define FIXTURE(name) "vfs://fixture/" name

enum vfs_mode { VFS_AVAILABLE, VFS_REFUSED, VFS_MISSING_READ };
enum vfs_fault { NORMAL_IO, REJECT_SEEK, EARLY_EOF, REJECT_SIZE, CANCEL_ON_READ, RESET_DURING_STREAM, UNLOAD_DURING_STREAM };
enum { READ_FRAGMENT = 257, PER_LOAD_BYTE_LIMIT = 128 * 1024 };

static struct {
    int root_fd;
    enum vfs_mode mode;
    enum vfs_fault fault;
    bool firmware, ps2;
} vfs;

static struct vfs_io {
    const char *primary;
    unsigned attempts, opens, closes, partial_reads, rejected_seeks, early_eofs;
    uint64_t bytes, companion_bytes, largest_file, highest_seek;
} io;

struct retro_vfs_file_handle {
    int fd;
    int64_t size;
    char uri[];
};

static void begin_io(const char *uri)
{
    CHECK(io.opens == io.closes);
    io = (struct vfs_io){ .primary = uri };
}

static void end_io(void)
{
    CHECK(io.opens == io.closes);
    io.primary = NULL;
}

static const char *RETRO_CALLCONV vfs_path(struct retro_vfs_file_handle *file)
{
    CHECK(file != NULL && io.primary != NULL);
    return file->uri;
}

static struct retro_vfs_file_handle *RETRO_CALLCONV vfs_open(const char *uri, unsigned mode, unsigned hints)
{
    (void)hints;
    CHECK(vfs.mode != VFS_REFUSED && io.primary != NULL);
    CHECK(mode == RETRO_VFS_FILE_ACCESS_READ);
    CHECK(uri != NULL && strncmp(uri, FIXTURE(""), sizeof(FIXTURE("")) - 1) == 0);
    ++io.attempts;
    const char *name = uri + sizeof(FIXTURE("")) - 1;
    if (!*name || *name == '/' || strchr(name, '\\') || strstr(name, ".."))
        return NULL;
    if (strcmp(name, "ps2.misleading") == 0)
        name = "ps1.iso";
    else if (strcmp(name, "ps1.misleading") == 0)
        name = "ps2.iso";
    int fd = openat(vfs.root_fd, name, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return NULL;
    struct stat statbuf;
    CHECK(fstat(fd, &statbuf) == 0);
    if (!S_ISREG(statbuf.st_mode)) {
        CHECK(close(fd) == 0);
        return NULL;
    }
    size_t length = strlen(uri) + 1;
    struct retro_vfs_file_handle *file = malloc(sizeof(*file) + length);
    CHECK(file != NULL && statbuf.st_size >= 0);
    file->fd = fd;
    file->size = statbuf.st_size;
    memcpy(file->uri, uri, length);
    if ((uint64_t)file->size > io.largest_file)
        io.largest_file = (uint64_t)file->size;
    ++io.opens;
    return file;
}

static int RETRO_CALLCONV vfs_close(struct retro_vfs_file_handle *file)
{
    CHECK(io.primary != NULL && file != NULL && io.closes < io.opens);
    CHECK(close(file->fd) == 0);
    free(file);
    ++io.closes;
    return 0;
}

static int64_t RETRO_CALLCONV vfs_size(struct retro_vfs_file_handle *file)
{
    CHECK(io.primary != NULL && file != NULL);
    return vfs.fault == REJECT_SIZE ? -1 : file->size;
}

static int64_t RETRO_CALLCONV vfs_tell(struct retro_vfs_file_handle *file)
{
    CHECK(io.primary != NULL && file != NULL);
    return lseek(file->fd, 0, SEEK_CUR);
}

static int64_t RETRO_CALLCONV vfs_seek(struct retro_vfs_file_handle *file, int64_t offset, int position)
{
    CHECK(io.primary != NULL && file != NULL);
    if (vfs.fault == REJECT_SEEK) {
        ++io.rejected_seeks;
        return -1;
    }
    int whence;
    switch (position) {
    case RETRO_VFS_SEEK_POSITION_START:   whence = SEEK_SET; break;
    case RETRO_VFS_SEEK_POSITION_CURRENT: whence = SEEK_CUR; break;
    case RETRO_VFS_SEEK_POSITION_END:     whence = SEEK_END; break;
    default: return -1;
    }
    int64_t pos = lseek(file->fd, offset, whence);
    if (pos >= 0 && (uint64_t)pos > io.highest_seek)
        io.highest_seek = (uint64_t)pos;
    return pos;
}

static int64_t RETRO_CALLCONV vfs_read(struct retro_vfs_file_handle *file, void *buffer, uint64_t length)
{
    CHECK(io.primary != NULL && file != NULL && (buffer != NULL || length == 0));
    if (vfs.fault == CANCEL_ON_READ && io.bytes == 0)
        core.retro_unload_game();
    if (vfs.fault == RESET_DURING_STREAM || vfs.fault == UNLOAD_DURING_STREAM) {
        enum vfs_fault fault = vfs.fault;
        vfs.fault = NORMAL_IO;
        if (fault == RESET_DURING_STREAM)
            core.retro_reset();
        else
            core.retro_unload_game();
    }
    if (vfs.fault == EARLY_EOF && io.bytes >= READ_FRAGMENT) {
        ++io.early_eofs;
        return 0;
    }
    if (vfs.firmware)
        CHECK(length <= 64 * 1024);
    ssize_t count = read(file->fd, buffer, length > READ_FRAGMENT ? READ_FRAGMENT : (size_t)length);
    if (count > 0) {
        io.bytes += (uint64_t)count;
        CHECK(io.bytes <= (vfs.ps2 ? 10 * 1024 * 1024 : vfs.firmware ? 4 * 524288 : PER_LOAD_BYTE_LIMIT));
        if (strcmp(file->uri, io.primary) != 0)
            io.companion_bytes += (uint64_t)count;
        if (count == READ_FRAGMENT && length > READ_FRAGMENT)
            ++io.partial_reads;
    }
    return count;
}

static int64_t RETRO_CALLCONV vfs_write(struct retro_vfs_file_handle *file, const void *buffer, uint64_t length)
{
    (void)file; (void)buffer; (void)length;
    CHECK(false && "unexpected VFS write");
    return -1;
}

static int RETRO_CALLCONV vfs_flush(struct retro_vfs_file_handle *file)
{
    CHECK(io.primary != NULL && file != NULL);
    return 0;
}

static int RETRO_CALLCONV vfs_remove(const char *path)
{
    (void)path;
    CHECK(false && "unexpected VFS remove");
    return -1;
}

static int RETRO_CALLCONV vfs_rename(const char *from, const char *to)
{
    (void)from; (void)to;
    CHECK(false && "unexpected VFS rename");
    return -1;
}

static bool offer_vfs(struct retro_vfs_interface_info *info)
{
    static struct retro_vfs_interface complete = {
        .get_path = vfs_path, .open = vfs_open, .close = vfs_close, .size = vfs_size,
        .tell = vfs_tell, .seek = vfs_seek, .read = vfs_read, .write = vfs_write,
        .flush = vfs_flush, .remove = vfs_remove, .rename = vfs_rename,
    };
    static struct retro_vfs_interface missing_read;
    CHECK(info != NULL && info->required_interface_version == 1);
    if (vfs.mode == VFS_REFUSED)
        return false;
    info->required_interface_version = 1;
    if (vfs.mode == VFS_MISSING_READ) {
        missing_read = complete;
        missing_read.read = NULL;
        info->iface = &missing_read;
    } else {
        info->iface = &complete;
    }
    return true;
}

#endif
