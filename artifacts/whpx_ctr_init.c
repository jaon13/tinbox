#define _GNU_SOURCE

#include <arpa/inet.h>
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/reboot.h>
#include <linux/vm_sockets.h>
#include <net/if.h>
#include <net/route.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define MAX_MOUNTS     16
#define MAX_FWDS       16
#define MAX_HOSTS      32
#define MAX_MESH_OUT   32
#define MAX_ARGS       64
#define MAX_ENV        128
#define MAX_CMDLINE    16384
#define MAX_FILE_BUF   262144
#define RELAY_BUF_SIZE 262144
#define RELAY_STACK_FALLBACK_SIZE 16384
#define RELAY_SOCK_BUF (1024 * 1024)
#define RELAY_VSOCK_MAX_BUF (2 * 1024 * 1024)
#define DEFAULT_MESH_VSOCK_PORT 19900U

static volatile sig_atomic_t g_shutdown_requested = 0;

static void handle_shutdown_signal(int sig) {
    (void)sig;
    g_shutdown_requested = 1;
}

static uint64_t monotonic_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000L);
}

struct mount_spec {
    char tag[128];
    char path[512];
};

struct bind_spec {
    char subpath[128];
    char path[512];
};

struct blkvol_spec {
    char dev[64];
    char path[512];
};

struct host_spec {
    char ip[32];
    char names[256];
};

struct mesh_out_spec {
    char ip[32];
    uint16_t port;
};

struct init_cfg {
    struct mount_spec mounts[MAX_MOUNTS];
    size_t mount_count;
    char vroot_tag[128];
    struct bind_spec binds[MAX_MOUNTS];
    size_t bind_count;
    struct blkvol_spec blkvols[MAX_MOUNTS];
    size_t blkvol_count;
    bool net_enabled;
    char net_ip[32];
    char net_mask[32];
    char net_gw[32];
    char net_dns[32];
    uint16_t fwds[MAX_FWDS];
    size_t fwd_count;
    struct host_spec hosts[MAX_HOSTS];
    size_t host_count;
    struct mesh_out_spec mesh_outs[MAX_MESH_OUT];
    size_t mesh_out_count;
    uint32_t mesh_vsock_port;
    bool tty_enabled;
    uint16_t tty_cols;
    uint16_t tty_rows;
    char cmd_file[512];
    char *sh_cmd;
    char *hex_args[MAX_ARGS];
    size_t hex_arg_count;
    char *extra_env[MAX_ENV];
    size_t extra_env_count;
    char *workdir_override;
    char user_override[128];
    uint16_t exec_port;
    char exec_token[128];
    char export_tar_tag[128];
};

struct json_cfg {
    char *entrypoint[MAX_ARGS];
    size_t entrypoint_count;
    char *cmd[MAX_ARGS];
    size_t cmd_count;
    char *env[MAX_ENV];
    size_t env_count;
    char *working_dir;
    char *user;
};

static int mkdir_p(const char *path, mode_t mode) {
    char buf[512];
    size_t len = strlen(path);
    if (len == 0 || len >= sizeof(buf)) {
        errno = EINVAL;
        return -1;
    }
    memcpy(buf, path, len + 1);
    while (len > 1 && buf[len - 1] == '/') {
        buf[--len] = '\0';
    }
    for (char *p = buf + 1; *p != '\0'; p++) {
        if (*p == '/') {
            *p = '\0';
            if (mkdir(buf, mode) != 0 && errno != EEXIST) {
                return -1;
            }
            *p = '/';
        }
    }
    if (mkdir(buf, mode) != 0 && errno != EEXIST) {
        return -1;
    }
    return 0;
}

static int mount_fs_if_needed(const char *src, const char *target, const char *fstype,
                              unsigned long flags, const char *data, bool required) {
    if (mkdir_p(target, 0755) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mkdir %s failed: %s\n", target, strerror(errno));
        return required ? -1 : 0;
    }
    if (mount(src, target, fstype, flags, data) != 0) {
        if (errno == EBUSY) {
            return 0;
        }
        fprintf(stderr, "[WHPX-CTR-INIT] mount %s (%s) -> %s failed: %s\n",
                src, fstype, target, strerror(errno));
        return required ? -1 : 0;
    }
    return 0;
}

static int read_entire_file(const char *path, char *buf, size_t cap, size_t *out_len) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        return -1;
    }
    size_t total = 0;
    while (total + 1 < cap) {
        ssize_t n = read(fd, buf + total, cap - 1 - total);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            close(fd);
            return -1;
        }
        if (n == 0) {
            break;
        }
        total += (size_t)n;
    }
    close(fd);
    buf[total] = '\0';
    if (out_len != NULL) {
        *out_len = total;
    }
    return 0;
}

static int b64_val(unsigned char c) {
    if (c >= 'A' && c <= 'Z') return c - 'A';
    if (c >= 'a' && c <= 'z') return c - 'a' + 26;
    if (c >= '0' && c <= '9') return c - '0' + 52;
    if (c == '+' || c == '-') return 62;
    if (c == '/' || c == '_') return 63;
    return -1;
}

static char *decode_base64(const char *src) {
    size_t len = strlen(src);
    char *out = malloc(len + 1);
    if (out == NULL) {
        return NULL;
    }
    size_t out_len = 0;
    int buf = 0;
    int bits = 0;
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)src[i];
        if (c == '=' || isspace(c)) {
            continue;
        }
        int v = b64_val(c);
        if (v < 0) {
            free(out);
            return NULL;
        }
        buf = (buf << 6) | v;
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            out[out_len++] = (char)((buf >> bits) & 0xFF);
        }
    }
    out[out_len] = '\0';
    return out;
}

static int hex_val(unsigned char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static char *decode_hex(const char *src) {
    size_t len = strlen(src);
    if ((len % 2) != 0) {
        return NULL;
    }
    char *out = malloc(len / 2 + 1);
    if (out == NULL) {
        return NULL;
    }
    for (size_t i = 0; i < len / 2; i++) {
        int hi = hex_val((unsigned char)src[i * 2]);
        int lo = hex_val((unsigned char)src[i * 2 + 1]);
        if (hi < 0 || lo < 0) {
            free(out);
            return NULL;
        }
        out[i] = (char)((hi << 4) | lo);
    }
    out[len / 2] = '\0';
    return out;
}

static void parse_cmdline_token(const char *tok, struct init_cfg *cfg) {
    if (strncmp(tok, "whpx.mount=", 11) == 0) {
        if (cfg->mount_count >= MAX_MOUNTS) {
            return;
        }
        const char *val = tok + 11;
        const char *colon = strchr(val, ':');
        if (colon == NULL || colon == val || colon[1] != '/') {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.mount token: %s\n", tok);
            return;
        }
        size_t tag_len = (size_t)(colon - val);
        size_t path_len = strlen(colon + 1);
        struct mount_spec *m = &cfg->mounts[cfg->mount_count];
        if (tag_len >= sizeof(m->tag) || path_len >= sizeof(m->path)) {
            fprintf(stderr, "[WHPX-CTR-INIT] whpx.mount too long: %s\n", tok);
            return;
        }
        memcpy(m->tag, val, tag_len);
        m->tag[tag_len] = '\0';
        memcpy(m->path, colon + 1, path_len + 1);
        cfg->mount_count++;
    } else if (strcmp(tok, "whpx.net=1") == 0) {
        cfg->net_enabled = true;
        strcpy(cfg->net_ip, "10.0.2.15");
        strcpy(cfg->net_mask, "255.255.255.0");
        strcpy(cfg->net_gw, "10.0.2.2");
        strcpy(cfg->net_dns, "10.0.2.3");
    } else if (strcmp(tok, "whpx.net=consomme") == 0) {
        cfg->net_enabled = true;
        strcpy(cfg->net_ip, "10.0.0.2");
        strcpy(cfg->net_mask, "255.255.255.0");
        strcpy(cfg->net_gw, "10.0.0.1");
        strcpy(cfg->net_dns, "10.0.0.1");
    } else if (strncmp(tok, "whpx.net=", 9) == 0) {
        const char *val = tok + 9;
        const char *c1 = strchr(val, ',');
        const char *c2 = (c1 != NULL) ? strchr(c1 + 1, ',') : NULL;
        if (c1 != NULL && c2 != NULL && strchr(c2 + 1, ',') == NULL) {
            size_t ip_len = (size_t)(c1 - val);
            size_t gw_len = (size_t)(c2 - (c1 + 1));
            size_t dns_len = strlen(c2 + 1);
            if (ip_len > 0 && ip_len < sizeof(cfg->net_ip) &&
                gw_len > 0 && gw_len < sizeof(cfg->net_gw) &&
                dns_len > 0 && dns_len < sizeof(cfg->net_dns)) {
                memcpy(cfg->net_ip, val, ip_len);
                cfg->net_ip[ip_len] = '\0';
                strcpy(cfg->net_mask, "255.255.255.0");
                memcpy(cfg->net_gw, c1 + 1, gw_len);
                cfg->net_gw[gw_len] = '\0';
                memcpy(cfg->net_dns, c2 + 1, dns_len + 1);
                cfg->net_enabled = true;
            }
        }
    } else if (strncmp(tok, "whpx.fwd=", 9) == 0) {
        if (cfg->fwd_count >= MAX_FWDS) {
            return;
        }
        char *end = NULL;
        unsigned long port = strtoul(tok + 9, &end, 10);
        if (end == tok + 9 || *end != '\0' || port == 0 || port > 65535) {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.fwd port: %s\n", tok);
            return;
        }
        cfg->fwds[cfg->fwd_count++] = (uint16_t)port;
    } else if (strncmp(tok, "whpx.cmd_file=", 14) == 0) {
        const char *val = tok + 14;
        if (strlen(val) < sizeof(cfg->cmd_file) && val[0] == '/') {
            strcpy(cfg->cmd_file, val);
        }
    } else if (strncmp(tok, "whpx.sh=", 8) == 0) {
        char *decoded = decode_base64(tok + 8);
        if (decoded != NULL) {
            free(cfg->sh_cmd);
            cfg->sh_cmd = decoded;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid base64 in whpx.sh\n");
        }
    } else if (strcmp(tok, "whpx.tty=1") == 0) {
        cfg->tty_enabled = true;
    } else if (strncmp(tok, "whpx.size=", 10) == 0) {
        const char *val = tok + 10;
        const char *x = strchr(val, 'x');
        if (x != NULL && x != val && x[1] != '\0') {
            char *end1 = NULL;
            char *end2 = NULL;
            unsigned long cols = strtoul(val, &end1, 10);
            unsigned long rows = strtoul(x + 1, &end2, 10);
            if (end1 == x && end2 != x + 1 && *end2 == '\0' &&
                cols >= 1 && cols <= 65535 && rows >= 1 && rows <= 65535) {
                cfg->tty_cols = (uint16_t)cols;
                cfg->tty_rows = (uint16_t)rows;
            }
        }
    } else if (strncmp(tok, "whpx.arg=", 9) == 0) {
        if (cfg->hex_arg_count >= MAX_ARGS - 1) {
            return;
        }
        char *decoded = decode_hex(tok + 9);
        if (decoded != NULL) {
            cfg->hex_args[cfg->hex_arg_count++] = decoded;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid hex in whpx.arg\n");
        }
    } else if (strncmp(tok, "whpx.vroot=", 11) == 0) {
        const char *val = tok + 11;
        if (val[0] != '\0' && strlen(val) < sizeof(cfg->vroot_tag)) {
            strcpy(cfg->vroot_tag, val);
        }
    } else if (strncmp(tok, "whpx.bind=", 10) == 0) {
        if (cfg->bind_count >= MAX_MOUNTS) {
            return;
        }
        const char *val = tok + 10;
        const char *colon = strchr(val, ':');
        if (colon == NULL || colon == val || colon[1] != '/') {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.bind token: %s\n", tok);
            return;
        }
        size_t sub_len = (size_t)(colon - val);
        size_t path_len = strlen(colon + 1);
        struct bind_spec *b = &cfg->binds[cfg->bind_count];
        if (sub_len >= sizeof(b->subpath) || path_len >= sizeof(b->path)) {
            fprintf(stderr, "[WHPX-CTR-INIT] whpx.bind too long: %s\n", tok);
            return;
        }
        memcpy(b->subpath, val, sub_len);
        b->subpath[sub_len] = '\0';
        memcpy(b->path, colon + 1, path_len + 1);
        cfg->bind_count++;
    } else if (strncmp(tok, "whpx.env=", 9) == 0) {
        if (cfg->extra_env_count >= MAX_ENV - 4) {
            return;
        }
        char *decoded = decode_base64(tok + 9);
        if (decoded != NULL) {
            cfg->extra_env[cfg->extra_env_count++] = decoded;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid base64 in whpx.env\n");
        }
    } else if (strncmp(tok, "whpx.workdir=", 13) == 0) {
        char *decoded = decode_base64(tok + 13);
        if (decoded != NULL) {
            free(cfg->workdir_override);
            cfg->workdir_override = decoded;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid base64 in whpx.workdir\n");
        }
    } else if (strncmp(tok, "whpx.exec_port=", 15) == 0) {
        char *end = NULL;
        unsigned long port = strtoul(tok + 15, &end, 10);
        if (end != tok + 15 && *end == '\0' && port > 0 && port <= 65535) {
            cfg->exec_port = (uint16_t)port;
        }
    } else if (strncmp(tok, "whpx.exec_token=", 16) == 0) {
        const char *val = tok + 16;
        if (val[0] != '\0' && strlen(val) < sizeof(cfg->exec_token)) {
            strcpy(cfg->exec_token, val);
        }
    } else if (strncmp(tok, "whpx.export_tar=", 16) == 0) {
        const char *val = tok + 16;
        if (val[0] != '\0' && strlen(val) < sizeof(cfg->export_tar_tag)) {
            strcpy(cfg->export_tar_tag, val);
        }
    } else if (strncmp(tok, "whpx.host=", 10) == 0) {
        if (cfg->host_count >= MAX_HOSTS) {
            return;
        }
        const char *val = tok + 10;
        const char *colon = strchr(val, ':');
        if (colon == NULL || colon == val || colon[1] == '\0') {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.host token: %s\n", tok);
            return;
        }
        size_t ip_len = (size_t)(colon - val);
        size_t names_len = strlen(colon + 1);
        struct host_spec *h = &cfg->hosts[cfg->host_count];
        if (ip_len >= sizeof(h->ip) || names_len >= sizeof(h->names)) {
            fprintf(stderr, "[WHPX-CTR-INIT] whpx.host too long: %s\n", tok);
            return;
        }
        memcpy(h->ip, val, ip_len);
        h->ip[ip_len] = '\0';
        memcpy(h->names, colon + 1, names_len + 1);
        cfg->host_count++;
    } else if (strncmp(tok, "whpx.mesh_out=", 14) == 0) {
        if (cfg->mesh_out_count >= MAX_MESH_OUT) {
            return;
        }
        const char *val = tok + 14;
        const char *colon = strchr(val, ':');
        if (colon == NULL || colon == val || colon[1] == '\0') {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.mesh_out token: %s\n", tok);
            return;
        }
        size_t ip_len = (size_t)(colon - val);
        char *end = NULL;
        unsigned long port = strtoul(colon + 1, &end, 10);
        struct mesh_out_spec *m = &cfg->mesh_outs[cfg->mesh_out_count];
        if (ip_len >= sizeof(m->ip) || end == colon + 1 || *end != '\0' ||
            port == 0 || port > 65535) {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.mesh_out token: %s\n", tok);
            return;
        }
        memcpy(m->ip, val, ip_len);
        m->ip[ip_len] = '\0';
        m->port = (uint16_t)port;
        cfg->mesh_out_count++;
    } else if (strncmp(tok, "whpx.blkvol=", 12) == 0) {
        if (cfg->blkvol_count >= MAX_MOUNTS) {
            return;
        }
        const char *val = tok + 12;
        const char *colon = strchr(val, ':');
        if (colon == NULL || colon == val || strncmp(val, "/dev/", 5) != 0 || colon[1] != '/') {
            fprintf(stderr, "[WHPX-CTR-INIT] invalid whpx.blkvol token: %s\n", tok);
            return;
        }
        size_t dev_len = (size_t)(colon - val);
        size_t path_len = strlen(colon + 1);
        struct blkvol_spec *bv = &cfg->blkvols[cfg->blkvol_count];
        if (dev_len >= sizeof(bv->dev) || path_len >= sizeof(bv->path)) {
            fprintf(stderr, "[WHPX-CTR-INIT] whpx.blkvol too long: %s\n", tok);
            return;
        }
        memcpy(bv->dev, val, dev_len);
        bv->dev[dev_len] = '\0';
        memcpy(bv->path, colon + 1, path_len + 1);
        cfg->blkvol_count++;
    } else if (strncmp(tok, "whpx.user=", 10) == 0) {
        const char *val = tok + 10;
        if (val[0] != '\0' && strlen(val) < sizeof(cfg->user_override)) {
            strcpy(cfg->user_override, val);
        }
    } else if (strncmp(tok, "whpx.mesh_vsock_port=", 21) == 0) {
        char *end = NULL;
        unsigned long port = strtoul(tok + 21, &end, 10);
        if (end != tok + 21 && *end == '\0' && port > 0 && port <= 65535) {
            cfg->mesh_vsock_port = (uint32_t)port;
        }
    }
}

static void parse_cmdline(struct init_cfg *cfg) {
    char cmdline[MAX_CMDLINE];
    strcpy(cfg->cmd_file, "/etc/whpx-ctr/cmd.txt");
    if (read_entire_file("/proc/cmdline", cmdline, sizeof(cmdline), NULL) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] failed to read /proc/cmdline: %s\n", strerror(errno));
        return;
    }
    char *p = cmdline;
    while (*p != '\0') {
        while (*p != '\0' && isspace((unsigned char)*p)) {
            p++;
        }
        if (*p == '\0') {
            break;
        }
        char tok[4096];
        size_t ti = 0;
        bool in_quote = false;
        while (*p != '\0') {
            if (*p == '"') {
                in_quote = !in_quote;
                p++;
                continue;
            }
            if (!in_quote && isspace((unsigned char)*p)) {
                break;
            }
            if (ti + 1 < sizeof(tok)) {
                tok[ti++] = *p;
            }
            p++;
        }
        tok[ti] = '\0';
        parse_cmdline_token(tok, cfg);
    }
}

static int setup_base_mounts(void) {
    (void)mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL);
    if (mount_fs_if_needed("proc", "/proc", "proc", 0, NULL, true) != 0) {
        return -1;
    }
    if (mount_fs_if_needed("sysfs", "/sys", "sysfs", 0, NULL, true) != 0) {
        return -1;
    }
    if (mount_fs_if_needed("devtmpfs", "/dev", "devtmpfs", 0, "mode=0755", false) != 0) {
        return -1;
    }
    (void)symlink("/proc/self/fd", "/dev/fd");
    (void)symlink("/proc/self/fd/0", "/dev/stdin");
    (void)symlink("/proc/self/fd/1", "/dev/stdout");
    (void)symlink("/proc/self/fd/2", "/dev/stderr");
    (void)mount_fs_if_needed("devpts", "/dev/pts", "devpts", 0, "gid=5,mode=620", false);
    (void)mount_fs_if_needed("tmpfs", "/dev/shm", "tmpfs", 0, "mode=1777", false);
    (void)chmod("/dev/shm", 01777);
    if (mount_fs_if_needed("tmpfs", "/tmp", "tmpfs", 0, "mode=1777", true) != 0) {
        return -1;
    }
    (void)mount_fs_if_needed("cgroup2", "/sys/fs/cgroup", "cgroup2", 0, NULL, false);
    return 0;
}

static int setup_overlay_and_chroot(const struct init_cfg *cfg,
                                    int *out_upper_fd, int *out_export_fd) {
    const char *upper = "/tmp/ovl/upper";
    const char *work = "/tmp/ovl/work";
    const char *merged = "/tmp/ovl/merged";

    *out_upper_fd = -1;
    *out_export_fd = -1;

    if (mkdir_p(upper, 0755) != 0 || mkdir_p(work, 0755) != 0 || mkdir_p(merged, 0755) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mkdir overlay dirs failed: %s\n", strerror(errno));
        return -1;
    }

    if (cfg->export_tar_tag[0] != '\0') {
        if (mkdir_p("/tmp/whpx_export", 0755) == 0 &&
            mount(cfg->export_tar_tag, "/tmp/whpx_export", "virtiofs", 0, NULL) == 0) {
            *out_export_fd = open("/tmp/whpx_export", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
            *out_upper_fd = open(upper, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
            if (*out_export_fd < 0 || *out_upper_fd < 0) {
                fprintf(stderr, "[WHPX-CTR-INIT] open export/upper fd failed: %s\n",
                        strerror(errno));
            }
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] mount export virtiofs %s failed: %s\n",
                    cfg->export_tar_tag, strerror(errno));
        }
    }

    char opts[256];
    snprintf(opts, sizeof(opts), "lowerdir=/,upperdir=%s,workdir=%s", upper, work);
    if (mount("overlay", merged, "overlay", 0, opts) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mount overlay failed: %s\n", strerror(errno));
        return -1;
    }

    const char *move_dirs[] = { "/proc", "/sys", "/dev" };
    for (size_t i = 0; i < sizeof(move_dirs) / sizeof(move_dirs[0]); i++) {
        char dst[128];
        snprintf(dst, sizeof(dst), "%s%s", merged, move_dirs[i]);
        if (mkdir_p(dst, 0755) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] mkdir %s failed: %s\n", dst, strerror(errno));
            return -1;
        }
        if (mount(move_dirs[i], dst, NULL, MS_MOVE, NULL) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] MS_MOVE %s -> %s failed: %s\n",
                    move_dirs[i], dst, strerror(errno));
            return -1;
        }
    }

    (void)mount_fs_if_needed("tmpfs", "/tmp/ovl/merged/tmp", "tmpfs", 0, "mode=1777", false);

    if (chroot(merged) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] chroot(%s) failed: %s\n", merged, strerror(errno));
        return -1;
    }
    if (chdir("/") != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] chdir(/) failed: %s\n", strerror(errno));
        return -1;
    }
    (void)chmod("/tmp", 01777);
    return 0;
}

static void mount_virtiofs_shares(const struct init_cfg *cfg) {
    for (size_t i = 0; i < cfg->mount_count; i++) {
        const struct mount_spec *m = &cfg->mounts[i];
        if (mkdir_p(m->path, 0755) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] mkdir virtiofs path %s failed: %s\n",
                    m->path, strerror(errno));
            continue;
        }
        if (mount(m->tag, m->path, "virtiofs", 0, NULL) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] mount virtiofs %s -> %s failed: %s\n",
                    m->tag, m->path, strerror(errno));
            continue;
        }
        fprintf(stderr, "[WHPX-CTR-INIT] mount virtiofs %s -> %s OK\n", m->tag, m->path);
    }

    if (cfg->vroot_tag[0] != '\0' && cfg->bind_count > 0) {
        const char *vroot = "/mnt/.whpx_vroot";
        if (mkdir_p(vroot, 0755) != 0 ||
            mount(cfg->vroot_tag, vroot, "virtiofs", 0, NULL) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] mount virtiofs vroot %s -> %s failed: %s\n",
                    cfg->vroot_tag, vroot, strerror(errno));
            return;
        }
        for (size_t i = 0; i < cfg->bind_count; i++) {
            const struct bind_spec *b = &cfg->binds[i];
            char src[640];
            snprintf(src, sizeof(src), "%s/%s", vroot, b->subpath);
            if (mkdir_p(b->path, 0755) != 0) {
                fprintf(stderr, "[WHPX-CTR-INIT] mkdir bind path %s failed: %s\n",
                        b->path, strerror(errno));
                continue;
            }
            if (mount(src, b->path, NULL, MS_BIND, NULL) != 0) {
                fprintf(stderr, "[WHPX-CTR-INIT] bind mount %s -> %s failed: %s\n",
                        src, b->path, strerror(errno));
                continue;
            }
            fprintf(stderr, "[WHPX-CTR-INIT] bind mount %s -> %s OK\n", src, b->path);
        }
    }
}

static bool is_empty_volume_dir(const char *path) {
    DIR *dp = opendir(path);
    if (dp == NULL) {
        return false;
    }
    bool empty = true;
    struct dirent *de;
    while ((de = readdir(dp)) != NULL) {
        if (strcmp(de->d_name, ".") == 0 ||
            strcmp(de->d_name, "..") == 0 ||
            strcmp(de->d_name, "lost+found") == 0) {
            continue;
        }
        empty = false;
        break;
    }
    closedir(dp);
    return empty;
}

static void mount_block_volumes(const struct init_cfg *cfg, bool has_fallback_user,
                                uid_t fallback_uid, gid_t fallback_gid) {
    for (size_t i = 0; i < cfg->blkvol_count; i++) {
        const struct blkvol_spec *bv = &cfg->blkvols[i];
        struct stat st;
        bool ready = false;
        for (int tries = 0; tries < 200; tries++) {
            if (stat(bv->dev, &st) == 0 && S_ISBLK(st.st_mode)) {
                ready = true;
                break;
            }
            usleep(10000);
        }
        if (!ready) {
            fprintf(stderr, "[WHPX-CTR-INIT] block device %s not ready for %s\n",
                    bv->dev, bv->path);
            continue;
        }
        struct stat pre_st;
        bool pre_exists = (stat(bv->path, &pre_st) == 0 && S_ISDIR(pre_st.st_mode));
        if (mkdir_p(bv->path, 0755) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] mkdir blkvol path %s failed: %s\n",
                    bv->path, strerror(errno));
            continue;
        }
        if (mount(bv->dev, bv->path, "ext4", 0, NULL) != 0) {
            if (errno != ENODEV || mount(bv->dev, bv->path, "ext2", 0, NULL) != 0) {
                fprintf(stderr, "[WHPX-CTR-INIT] mount blkvol %s -> %s failed: %s\n",
                        bv->dev, bv->path, strerror(errno));
                continue;
            }
        }
        fprintf(stderr, "[WHPX-CTR-INIT] mount blkvol %s (ext4) -> %s OK\n", bv->dev, bv->path);

        struct stat post_st;
        if (stat(bv->path, &post_st) == 0 &&
            post_st.st_uid == 0 &&
            post_st.st_gid == 0 &&
            is_empty_volume_dir(bv->path)) {
            if (pre_exists && (pre_st.st_uid != 0 || pre_st.st_gid != 0)) {
                if (chown(bv->path, pre_st.st_uid, pre_st.st_gid) == 0) {
                    (void)chmod(bv->path, pre_st.st_mode & 07777);
                    fprintf(stderr, "[WHPX-CTR-INIT] volume %s initialized ownership %u:%u\n",
                            bv->path, (unsigned)pre_st.st_uid, (unsigned)pre_st.st_gid);
                }
            } else if (has_fallback_user && (fallback_uid != 0 || fallback_gid != 0)) {
                if (chown(bv->path, fallback_uid, fallback_gid) == 0) {
                    fprintf(stderr, "[WHPX-CTR-INIT] volume %s initialized ownership %u:%u\n",
                            bv->path, (unsigned)fallback_uid, (unsigned)fallback_gid);
                }
            }
        }
    }
}

static void unmount_block_volumes(const struct init_cfg *cfg) {
    if (cfg->blkvol_count == 0) {
        return;
    }
    sync();
    for (size_t i = cfg->blkvol_count; i > 0; i--) {
        const struct blkvol_spec *bv = &cfg->blkvols[i - 1];
        if (umount(bv->path) != 0) {
            (void)umount2(bv->path, MNT_DETACH);
        }
    }
    sync();
}

static int set_if_addr(int sock, const char *ifname, unsigned long req, const char *ip) {
    struct ifreq ifr;
    memset(&ifr, 0, sizeof(ifr));
    strncpy(ifr.ifr_name, ifname, IFNAMSIZ - 1);
    struct sockaddr_in *sin = (struct sockaddr_in *)&ifr.ifr_addr;
    sin->sin_family = AF_INET;
    if (inet_pton(AF_INET, ip, &sin->sin_addr) != 1) {
        errno = EINVAL;
        return -1;
    }
    return ioctl(sock, req, &ifr);
}

static int set_if_flags(int sock, const char *ifname, short add_flags) {
    struct ifreq ifr;
    memset(&ifr, 0, sizeof(ifr));
    strncpy(ifr.ifr_name, ifname, IFNAMSIZ - 1);
    if (ioctl(sock, SIOCGIFFLAGS, &ifr) != 0) {
        return -1;
    }
    ifr.ifr_flags |= add_flags;
    return ioctl(sock, SIOCSIFFLAGS, &ifr);
}

static int add_default_gw(int sock, const char *ifname, const char *gw) {
    struct rtentry rt;
    memset(&rt, 0, sizeof(rt));
    struct sockaddr_in *dst = (struct sockaddr_in *)&rt.rt_dst;
    struct sockaddr_in *mask = (struct sockaddr_in *)&rt.rt_genmask;
    struct sockaddr_in *gate = (struct sockaddr_in *)&rt.rt_gateway;
    dst->sin_family = AF_INET;
    mask->sin_family = AF_INET;
    gate->sin_family = AF_INET;
    if (inet_pton(AF_INET, gw, &gate->sin_addr) != 1) {
        errno = EINVAL;
        return -1;
    }
    rt.rt_flags = RTF_UP | RTF_GATEWAY;
    rt.rt_dev = (char *)ifname;
    if (ioctl(sock, SIOCADDRT, &rt) != 0 && errno != EEXIST) {
        return -1;
    }
    return 0;
}

static void write_resolv_conf(const char *dns_ip) {
    (void)mkdir_p("/etc", 0755);
    (void)unlink("/etc/resolv.conf");
    int fd = open("/etc/resolv.conf", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] open /etc/resolv.conf failed: %s\n", strerror(errno));
        return;
    }
    char content[96];
    snprintf(content, sizeof(content), "nameserver %s\n", dns_ip);
    size_t len = strlen(content);
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, content + off, len - off);
        if (n < 0) {
            if (errno == EINTR) continue;
            break;
        }
        off += (size_t)n;
    }
    close(fd);
}

static void setup_loopback(void) {
    int sock = socket(AF_INET, SOCK_DGRAM, 0);
    if (sock < 0) {
        return;
    }
    if (set_if_addr(sock, "lo", SIOCSIFADDR, "127.0.0.1") != 0 ||
        set_if_addr(sock, "lo", SIOCSIFNETMASK, "255.0.0.0") != 0 ||
        set_if_flags(sock, "lo", IFF_UP | IFF_LOOPBACK | IFF_RUNNING) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] configure lo failed: %s\n", strerror(errno));
    }
    close(sock);
}

static void setup_network(const struct init_cfg *cfg) {
    const char *ip = cfg->net_ip[0] != '\0' ? cfg->net_ip : "10.0.2.15";
    const char *mask = cfg->net_mask[0] != '\0' ? cfg->net_mask : "255.255.255.0";
    const char *gw = cfg->net_gw[0] != '\0' ? cfg->net_gw : "10.0.2.2";
    const char *dns = cfg->net_dns[0] != '\0' ? cfg->net_dns : "10.0.2.3";

    int sock = socket(AF_INET, SOCK_DGRAM, 0);
    if (sock < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] net socket failed: %s\n", strerror(errno));
        return;
    }

    int ready = -1;
    for (int i = 0; i < 50; i++) {
        if (set_if_flags(sock, "eth0", 0) == 0) {
            ready = 0;
            break;
        }
        if (errno != ENODEV) {
            break;
        }
        usleep(10000);
    }

    if (ready != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] eth0 not present: %s\n", strerror(errno));
        close(sock);
        return;
    }

    if (set_if_addr(sock, "eth0", SIOCSIFADDR, ip) != 0 ||
        set_if_addr(sock, "eth0", SIOCSIFNETMASK, mask) != 0 ||
        set_if_flags(sock, "eth0", IFF_UP | IFF_RUNNING) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] configure eth0 failed: %s\n", strerror(errno));
        close(sock);
        return;
    }

    if (add_default_gw(sock, "eth0", gw) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] add default route failed: %s\n", strerror(errno));
    }

    /* Send a 1-byte UDP datagram to gw:9 (discard) so guest eth0 resolves ARP immediately
     * and populates host consomme/VirtioNet ARP tables before any inbound TCP SYN arrives. */
    struct sockaddr_in gw_addr;
    memset(&gw_addr, 0, sizeof(gw_addr));
    gw_addr.sin_family = AF_INET;
    gw_addr.sin_port = htons(9);
    if (inet_pton(AF_INET, gw, &gw_addr.sin_addr) == 1) {
        uint8_t ping_byte = 0;
        (void)sendto(sock, &ping_byte, 1, MSG_DONTWAIT,
                     (struct sockaddr *)&gw_addr, sizeof(gw_addr));
    }
    close(sock);

    write_resolv_conf(dns);
    fprintf(stderr,
            "[WHPX-CTR-INIT] net up: lo=127.0.0.1/8 eth0=%s/24 gw=%s dns=%s\n",
            ip, gw, dns);
}

static ssize_t write_all(int fd, const uint8_t *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, len - off);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        off += (size_t)n;
    }
    return (ssize_t)off;
}

static void tune_tcp_socket(int fd) {
    int one = 1;
    int sock_buf = RELAY_SOCK_BUF;
    (void)setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    (void)setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &sock_buf, sizeof(sock_buf));
    (void)setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sock_buf, sizeof(sock_buf));
}

static void tune_vsock_socket(int fd) {
    uint64_t max_b = RELAY_VSOCK_MAX_BUF;
    uint64_t buf_b = RELAY_SOCK_BUF;
    (void)setsockopt(fd, AF_VSOCK, SO_VM_SOCKETS_BUFFER_MAX_SIZE, &max_b, sizeof(max_b));
    (void)setsockopt(fd, AF_VSOCK, SO_VM_SOCKETS_BUFFER_SIZE, &buf_b, sizeof(buf_b));
}

static void set_nonblocking_fd(int fd) {
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) {
        (void)fcntl(fd, F_SETFL, flags | O_NONBLOCK);
    }
}

static void relay_bidirectional(int fd_a, int fd_b) {
    uint8_t stack_ab[RELAY_STACK_FALLBACK_SIZE];
    uint8_t stack_ba[RELAY_STACK_FALLBACK_SIZE];
    uint8_t *heap_ab = malloc(RELAY_BUF_SIZE);
    uint8_t *heap_ba = malloc(RELAY_BUF_SIZE);
    uint8_t *buf_ab = (heap_ab != NULL) ? heap_ab : stack_ab;
    uint8_t *buf_ba = (heap_ba != NULL) ? heap_ba : stack_ba;
    size_t cap_ab = (heap_ab != NULL) ? RELAY_BUF_SIZE : sizeof(stack_ab);
    size_t cap_ba = (heap_ba != NULL) ? RELAY_BUF_SIZE : sizeof(stack_ba);

    set_nonblocking_fd(fd_a);
    set_nonblocking_fd(fd_b);

    size_t off_ab = 0, len_ab = 0;
    size_t off_ba = 0, len_ba = 0;
    bool eof_a = false, eof_b = false;
    bool shut_b_wr = false, shut_a_wr = false;

    while (!(eof_a && len_ab == 0 && eof_b && len_ba == 0)) {
        struct pollfd fds[2];
        memset(fds, 0, sizeof(fds));
        fds[0].fd = fd_a;
        fds[1].fd = fd_b;
        if (!eof_a && len_ab < cap_ab) {
            fds[0].events |= POLLIN;
        }
        if (len_ba > 0) {
            fds[0].events |= POLLOUT;
        }
        if (!eof_b && len_ba < cap_ba) {
            fds[1].events |= POLLIN;
        }
        if (len_ab > 0) {
            fds[1].events |= POLLOUT;
        }

        if (fds[0].events == 0 && fds[1].events == 0) {
            break;
        }

        int rc = poll(fds, 2, -1);
        if (rc < 0) {
            if (errno == EINTR) continue;
            break;
        }

        if ((fds[0].revents & POLLNVAL) || (fds[1].revents & POLLNVAL)) {
            break;
        }

        /* Drain A -> buf_ab */
        while (!eof_a && len_ab < cap_ab) {
            if (len_ab == 0) {
                off_ab = 0;
            } else if (off_ab > 0 && off_ab + len_ab == cap_ab) {
                memmove(buf_ab, buf_ab + off_ab, len_ab);
                off_ab = 0;
            }
            size_t avail = cap_ab - (off_ab + len_ab);
            if (avail == 0) {
                break;
            }
            ssize_t n = read(fd_a, buf_ab + off_ab + len_ab, avail);
            if (n > 0) {
                len_ab += (size_t)n;
            } else if (n == 0) {
                eof_a = true;
                break;
            } else if (errno == EINTR) {
                continue;
            } else if (errno == EAGAIN || errno == EWOULDBLOCK) {
                break;
            } else {
                eof_a = true;
                break;
            }
        }

        /* Flush buf_ab -> B */
        while (len_ab > 0) {
            ssize_t n = write(fd_b, buf_ab + off_ab, len_ab);
            if (n > 0) {
                off_ab += (size_t)n;
                len_ab -= (size_t)n;
                if (len_ab == 0) {
                    off_ab = 0;
                }
            } else if (n < 0 && errno == EINTR) {
                continue;
            } else if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                break;
            } else {
                len_ab = 0;
                off_ab = 0;
                eof_a = true;
                eof_b = true;
                break;
            }
        }

        if (eof_a && len_ab == 0 && !shut_b_wr) {
            (void)shutdown(fd_b, SHUT_WR);
            shut_b_wr = true;
        }

        /* Drain B -> buf_ba */
        while (!eof_b && len_ba < cap_ba) {
            if (len_ba == 0) {
                off_ba = 0;
            } else if (off_ba > 0 && off_ba + len_ba == cap_ba) {
                memmove(buf_ba, buf_ba + off_ba, len_ba);
                off_ba = 0;
            }
            size_t avail = cap_ba - (off_ba + len_ba);
            if (avail == 0) {
                break;
            }
            ssize_t n = read(fd_b, buf_ba + off_ba + len_ba, avail);
            if (n > 0) {
                len_ba += (size_t)n;
            } else if (n == 0) {
                eof_b = true;
                break;
            } else if (errno == EINTR) {
                continue;
            } else if (errno == EAGAIN || errno == EWOULDBLOCK) {
                break;
            } else {
                eof_b = true;
                break;
            }
        }

        /* Flush buf_ba -> A */
        while (len_ba > 0) {
            ssize_t n = write(fd_a, buf_ba + off_ba, len_ba);
            if (n > 0) {
                off_ba += (size_t)n;
                len_ba -= (size_t)n;
                if (len_ba == 0) {
                    off_ba = 0;
                }
            } else if (n < 0 && errno == EINTR) {
                continue;
            } else if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                break;
            } else {
                len_ba = 0;
                off_ba = 0;
                eof_a = true;
                eof_b = true;
                break;
            }
        }

        if (eof_b && len_ba == 0 && !shut_a_wr) {
            (void)shutdown(fd_a, SHUT_WR);
            shut_a_wr = true;
        }
    }

    free(heap_ab);
    free(heap_ba);
    close(fd_a);
    close(fd_b);
}

static void run_vsock_forwarder(uint16_t port) {
    (void)setpgid(0, 0);
    (void)signal(SIGCHLD, SIG_IGN);
    (void)signal(SIGPIPE, SIG_IGN);

    int srv = socket(AF_VSOCK, SOCK_STREAM, 0);
    if (srv < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] vsock socket(port=%u) failed: %s\n",
                (unsigned)port, strerror(errno));
        _exit(1);
    }

    struct sockaddr_vm addr;
    memset(&addr, 0, sizeof(addr));
    addr.svm_family = AF_VSOCK;
    addr.svm_cid = VMADDR_CID_ANY;
    addr.svm_port = port;

    tune_vsock_socket(srv);

    if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] vsock bind(port=%u) failed: %s\n",
                (unsigned)port, strerror(errno));
        close(srv);
        _exit(1);
    }
    if (listen(srv, 32) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] vsock listen(port=%u) failed: %s\n",
                (unsigned)port, strerror(errno));
        close(srv);
        _exit(1);
    }

    fprintf(stderr, "[WHPX-CTR-INIT] fwd vsock:%u -> 127.0.0.1:%u\n",
            (unsigned)port, (unsigned)port);

    for (;;) {
        int cli = accept(srv, NULL, NULL);
        if (cli < 0) {
            if (errno == EINTR) continue;
            break;
        }
        pid_t rpid = fork();
        if (rpid == 0) {
            close(srv);
            tune_vsock_socket(cli);
            int tcp = socket(AF_INET, SOCK_STREAM, 0);
            if (tcp < 0) {
                close(cli);
                _exit(1);
            }
            tune_tcp_socket(tcp);
            struct sockaddr_in dst;
            memset(&dst, 0, sizeof(dst));
            dst.sin_family = AF_INET;
            dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
            dst.sin_port = htons(port);
            if (connect(tcp, (struct sockaddr *)&dst, sizeof(dst)) != 0) {
                close(tcp);
                close(cli);
                _exit(0);
            }
            relay_bidirectional(cli, tcp);
            _exit(0);
        }
        close(cli);
    }
    close(srv);
    _exit(0);
}

static size_t start_vsock_forwarders(const struct init_cfg *cfg, pid_t *fwd_pids) {
    size_t started = 0;
    for (size_t i = 0; i < cfg->fwd_count; i++) {
        pid_t pid = fork();
        if (pid == 0) {
            (void)signal(SIGUSR1, SIG_IGN);
            run_vsock_forwarder(cfg->fwds[i]);
            _exit(1);
        } else if (pid > 0) {
            fwd_pids[started++] = pid;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] fork forwarder(%u) failed: %s\n",
                    (unsigned)cfg->fwds[i], strerror(errno));
        }
    }
    return started;
}

static void write_hosts_entries(const struct init_cfg *cfg) {
    if (cfg->host_count == 0) {
        return;
    }
    (void)mkdir_p("/etc", 0755);
    int fd = open("/etc/hosts", O_WRONLY | O_CREAT | O_APPEND, 0644);
    if (fd < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] open /etc/hosts failed: %s\n", strerror(errno));
        return;
    }
    struct stat st;
    if (fstat(fd, &st) == 0 && st.st_size == 0) {
        const char *hdr = "127.0.0.1 localhost\n::1 localhost\n";
        (void)write_all(fd, (const uint8_t *)hdr, strlen(hdr));
    } else {
        const char *nl = "\n";
        (void)write_all(fd, (const uint8_t *)nl, 1);
    }
    for (size_t i = 0; i < cfg->host_count; i++) {
        char names_sp[256];
        size_t nlen = strlen(cfg->hosts[i].names);
        if (nlen >= sizeof(names_sp)) {
            nlen = sizeof(names_sp) - 1;
        }
        for (size_t j = 0; j < nlen; j++) {
            names_sp[j] = (cfg->hosts[i].names[j] == ',') ? ' ' : cfg->hosts[i].names[j];
        }
        names_sp[nlen] = '\0';
        char line[320];
        int len = snprintf(line, sizeof(line), "%s %s\n", cfg->hosts[i].ip, names_sp);
        if (len > 0) {
            (void)write_all(fd, (const uint8_t *)line, (size_t)len);
        }
    }
    close(fd);
}

static void run_mesh_out_forwarder(const struct mesh_out_spec *spec, uint32_t vsock_port) {
    (void)setpgid(0, 0);
    (void)signal(SIGCHLD, SIG_IGN);
    (void)signal(SIGPIPE, SIG_IGN);
    (void)signal(SIGUSR1, SIG_IGN);

    struct in_addr bind_ip;
    if (inet_pton(AF_INET, spec->ip, &bind_ip) != 1) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_out invalid ip %s\n", spec->ip);
        _exit(1);
    }

    int srv = socket(AF_INET, SOCK_STREAM, 0);
    if (srv < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_out socket(%s:%u) failed: %s\n",
                spec->ip, (unsigned)spec->port, strerror(errno));
        _exit(1);
    }
    int one = 1;
    (void)setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr = bind_ip;
    addr.sin_port = htons(spec->port);

    if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_out bind(%s:%u) failed: %s\n",
                spec->ip, (unsigned)spec->port, strerror(errno));
        close(srv);
        _exit(1);
    }
    if (listen(srv, 32) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_out listen(%s:%u) failed: %s\n",
                spec->ip, (unsigned)spec->port, strerror(errno));
        close(srv);
        _exit(1);
    }

    fprintf(stderr, "[WHPX-CTR-INIT] mesh_out %s:%u -> vsock:2:%u\n",
            spec->ip, (unsigned)spec->port, (unsigned)vsock_port);

    uint8_t route_hdr[6];
    memcpy(route_hdr, &bind_ip.s_addr, 4);
    route_hdr[4] = (uint8_t)((spec->port >> 8) & 0xFFU);
    route_hdr[5] = (uint8_t)(spec->port & 0xFFU);

    for (;;) {
        int cli = accept(srv, NULL, NULL);
        if (cli < 0) {
            if (errno == EINTR) continue;
            break;
        }
        pid_t rpid = fork();
        if (rpid == 0) {
            close(srv);
            tune_tcp_socket(cli);
            int vs = socket(AF_VSOCK, SOCK_STREAM, 0);
            if (vs < 0) {
                close(cli);
                _exit(1);
            }
            tune_vsock_socket(vs);
            struct sockaddr_vm vaddr;
            memset(&vaddr, 0, sizeof(vaddr));
            vaddr.svm_family = AF_VSOCK;
            vaddr.svm_cid = VMADDR_CID_HOST;
            vaddr.svm_port = vsock_port;
            if (connect(vs, (struct sockaddr *)&vaddr, sizeof(vaddr)) != 0) {
                close(vs);
                close(cli);
                _exit(0);
            }
            if (write_all(vs, route_hdr, sizeof(route_hdr)) < 0) {
                close(vs);
                close(cli);
                _exit(0);
            }
            relay_bidirectional(cli, vs);
            _exit(0);
        }
        close(cli);
    }
    close(srv);
    _exit(0);
}

static void warm_mesh_vsock(uint32_t vsock_port) {
    uint64_t t0 = monotonic_ms();
    int vs = socket(AF_VSOCK, SOCK_STREAM, 0);
    if (vs < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_vsock warmup socket failed: %s\n", strerror(errno));
        return;
    }
    struct timeval tv;
    tv.tv_sec = 0;
    tv.tv_usec = 500000;
    (void)setsockopt(vs, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    (void)setsockopt(vs, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

    struct sockaddr_vm vaddr;
    memset(&vaddr, 0, sizeof(vaddr));
    vaddr.svm_family = AF_VSOCK;
    vaddr.svm_cid = VMADDR_CID_HOST;
    vaddr.svm_port = vsock_port;

    if (connect(vs, (struct sockaddr *)&vaddr, sizeof(vaddr)) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] mesh_vsock warmup connect(port=%u) failed: %s\n",
                (unsigned)vsock_port, strerror(errno));
        close(vs);
        return;
    }

    uint8_t warm_hdr[6] = {0, 0, 0, 0, 0, 0};
    if (write_all(vs, warm_hdr, sizeof(warm_hdr)) == (ssize_t)sizeof(warm_hdr)) {
        uint8_t ack[2] = {0, 0};
        size_t got = 0;
        while (got < sizeof(ack)) {
            ssize_t n = read(vs, ack + got, sizeof(ack) - got);
            if (n < 0) {
                if (errno == EINTR) continue;
                break;
            }
            if (n == 0) break;
            got += (size_t)n;
        }
        uint64_t dt = monotonic_ms() - t0;
        if (got == 2 && ack[0] == 'O' && ack[1] == 'K') {
            fprintf(stderr, "[WHPX-CTR-INIT] mesh_vsock warmup OK (port=%u, %llums)\n",
                    (unsigned)vsock_port, (unsigned long long)dt);
        }
    }
    close(vs);
}

static size_t start_mesh_out_forwarders(const struct init_cfg *cfg, pid_t *mesh_pids) {
    size_t started = 0;
    uint32_t vport = cfg->mesh_vsock_port > 0 ? cfg->mesh_vsock_port : DEFAULT_MESH_VSOCK_PORT;
    if (cfg->mesh_out_count > 0) {
        warm_mesh_vsock(vport);
    }
    for (size_t i = 0; i < cfg->mesh_out_count; i++) {
        pid_t pid = fork();
        if (pid == 0) {
            run_mesh_out_forwarder(&cfg->mesh_outs[i], vport);
            _exit(1);
        } else if (pid > 0) {
            mesh_pids[started++] = pid;
        } else {
            fprintf(stderr, "[WHPX-CTR-INIT] fork mesh_out(%s:%u) failed: %s\n",
                    cfg->mesh_outs[i].ip, (unsigned)cfg->mesh_outs[i].port, strerror(errno));
        }
    }
    return started;
}

/* Minimal JSON helpers for /etc/whpx-ctr/config.json */
static void json_skip_ws(const char **p) {
    while (**p != '\0' && isspace((unsigned char)**p)) {
        (*p)++;
    }
}

static char *json_parse_string(const char **p) {
    json_skip_ws(p);
    if (**p != '"') {
        return NULL;
    }
    (*p)++;
    size_t cap = 64;
    size_t len = 0;
    char *out = malloc(cap);
    if (out == NULL) {
        return NULL;
    }
    while (**p != '\0' && **p != '"') {
        char ch = **p;
        (*p)++;
        if (ch == '\\' && **p != '\0') {
            char esc = **p;
            (*p)++;
            switch (esc) {
                case '"':  ch = '"'; break;
                case '\\': ch = '\\'; break;
                case '/':  ch = '/'; break;
                case 'b':  ch = '\b'; break;
                case 'f':  ch = '\f'; break;
                case 'n':  ch = '\n'; break;
                case 'r':  ch = '\r'; break;
                case 't':  ch = '\t'; break;
                case 'u': {
                    unsigned int code = 0;
                    for (int k = 0; k < 4 && **p != '\0'; k++) {
                        int hv = hex_val((unsigned char)**p);
                        if (hv < 0) break;
                        code = (code << 4) | (unsigned int)hv;
                        (*p)++;
                    }
                    ch = (code < 0x80) ? (char)code : '?';
                    break;
                }
                default: ch = esc; break;
            }
        }
        if (len + 2 >= cap) {
            cap *= 2;
            char *tmp = realloc(out, cap);
            if (tmp == NULL) {
                free(out);
                return NULL;
            }
            out = tmp;
        }
        out[len++] = ch;
    }
    if (**p == '"') {
        (*p)++;
    }
    out[len] = '\0';
    return out;
}

static void json_skip_value(const char **p) {
    json_skip_ws(p);
    if (**p == '"') {
        char *s = json_parse_string(p);
        free(s);
    } else if (**p == '{') {
        (*p)++;
        int depth = 1;
        while (**p != '\0' && depth > 0) {
            if (**p == '"') {
                char *s = json_parse_string(p);
                free(s);
                continue;
            }
            if (**p == '{') depth++;
            else if (**p == '}') depth--;
            (*p)++;
        }
    } else if (**p == '[') {
        (*p)++;
        int depth = 1;
        while (**p != '\0' && depth > 0) {
            if (**p == '"') {
                char *s = json_parse_string(p);
                free(s);
                continue;
            }
            if (**p == '[') depth++;
            else if (**p == ']') depth--;
            (*p)++;
        }
    } else {
        while (**p != '\0' && **p != ',' && **p != '}' && **p != ']' &&
               !isspace((unsigned char)**p)) {
            (*p)++;
        }
    }
}

static void json_parse_string_array(const char **p, char **arr, size_t *count, size_t max_items) {
    json_skip_ws(p);
    if (**p != '[') {
        json_skip_value(p);
        return;
    }
    (*p)++;
    for (size_t i = 0; i < *count; i++) {
        free(arr[i]);
        arr[i] = NULL;
    }
    *count = 0;
    for (;;) {
        json_skip_ws(p);
        if (**p == '\0' || **p == ']') {
            if (**p == ']') (*p)++;
            break;
        }
        char *s = json_parse_string(p);
        if (s != NULL) {
            if (*count < max_items - 1) {
                arr[(*count)++] = s;
            } else {
                free(s);
            }
        } else {
            json_skip_value(p);
        }
        json_skip_ws(p);
        if (**p == ',') {
            (*p)++;
        }
    }
}

static void json_parse_config_object(const char **p, struct json_cfg *jcfg) {
    json_skip_ws(p);
    if (**p != '{') {
        json_skip_value(p);
        return;
    }
    (*p)++;
    for (;;) {
        json_skip_ws(p);
        if (**p == '\0' || **p == '}') {
            if (**p == '}') (*p)++;
            break;
        }
        char *key = json_parse_string(p);
        if (key == NULL) {
            break;
        }
        json_skip_ws(p);
        if (**p == ':') {
            (*p)++;
        }
        if (strcasecmp(key, "entrypoint") == 0) {
            json_parse_string_array(p, jcfg->entrypoint, &jcfg->entrypoint_count, MAX_ARGS);
        } else if (strcasecmp(key, "cmd") == 0) {
            json_parse_string_array(p, jcfg->cmd, &jcfg->cmd_count, MAX_ARGS);
        } else if (strcasecmp(key, "env") == 0) {
            json_parse_string_array(p, jcfg->env, &jcfg->env_count, MAX_ENV);
        } else if (strcasecmp(key, "working_dir") == 0 || strcasecmp(key, "workingdir") == 0) {
            json_skip_ws(p);
            if (**p == '"') {
                free(jcfg->working_dir);
                jcfg->working_dir = json_parse_string(p);
            } else {
                json_skip_value(p);
            }
        } else if (strcasecmp(key, "user") == 0) {
            json_skip_ws(p);
            if (**p == '"') {
                free(jcfg->user);
                jcfg->user = json_parse_string(p);
            } else {
                json_skip_value(p);
            }
        } else if (strcmp(key, "config") == 0) {
            json_parse_config_object(p, jcfg);
        } else {
            json_skip_value(p);
        }
        free(key);
        json_skip_ws(p);
        if (**p == ',') {
            (*p)++;
        }
    }
}

static void load_json_config(struct json_cfg *jcfg) {
    memset(jcfg, 0, sizeof(*jcfg));
    char *buf = malloc(MAX_FILE_BUF);
    if (buf == NULL) {
        return;
    }
    if (read_entire_file("/etc/whpx-ctr/config.json", buf, MAX_FILE_BUF, NULL) == 0) {
        const char *p = buf;
        json_parse_config_object(&p, jcfg);
    }
    free(buf);
}

static size_t load_cmd_file(const char *path, char **args, size_t max_args) {
    char *buf = malloc(MAX_FILE_BUF);
    if (buf == NULL) {
        return 0;
    }
    size_t len = 0;
    if (read_entire_file(path, buf, MAX_FILE_BUF, &len) != 0 || len == 0) {
        free(buf);
        return 0;
    }

    bool has_nul = (memchr(buf, '\0', len) != NULL);
    char delim = has_nul ? '\0' : '\n';
    size_t count = 0;
    size_t start = 0;
    for (size_t i = 0; i <= len && count < max_args - 1; i++) {
        if (i == len || buf[i] == delim) {
            size_t tok_len = i - start;
            if (!has_nul && tok_len > 0 && buf[start + tok_len - 1] == '\r') {
                tok_len--;
            }
            if (tok_len > 0 || (has_nul && i < len)) {
                char *s = malloc(tok_len + 1);
                if (s != NULL) {
                    memcpy(s, buf + start, tok_len);
                    s[tok_len] = '\0';
                    args[count++] = s;
                }
            }
            start = i + 1;
        }
    }
    free(buf);
    return count;
}

static bool env_has_key(char **envp, size_t count, const char *key) {
    size_t klen = strlen(key);
    for (size_t i = 0; i < count; i++) {
        if (strncmp(envp[i], key, klen) == 0 && envp[i][klen] == '=') {
            return true;
        }
    }
    return false;
}

static void env_set_entry(char **out_env, size_t *n, size_t max_entries, char *kv) {
    if (kv == NULL) {
        return;
    }
    const char *eq = strchr(kv, '=');
    if (eq == NULL || eq == kv) {
        return;
    }
    size_t klen = (size_t)(eq - kv);
    for (size_t i = 0; i < *n; i++) {
        if (strncmp(out_env[i], kv, klen) == 0 && out_env[i][klen] == '=') {
            out_env[i] = kv;
            return;
        }
    }
    if (*n < max_entries) {
        out_env[(*n)++] = kv;
    }
}

static void build_env_merged(const struct init_cfg *cfg, const struct json_cfg *jcfg,
                             char **extra_env, size_t extra_env_count, bool tty_mode,
                             const char *default_home_env, char **out_env, size_t max_env) {
    size_t n = 0;
    size_t limit = (max_env > 4) ? (max_env - 4) : 0;
    for (size_t i = 0; i < jcfg->env_count; i++) {
        env_set_entry(out_env, &n, limit, jcfg->env[i]);
    }
    for (size_t i = 0; i < cfg->extra_env_count; i++) {
        env_set_entry(out_env, &n, limit, cfg->extra_env[i]);
    }
    for (size_t i = 0; i < extra_env_count; i++) {
        env_set_entry(out_env, &n, limit, extra_env[i]);
    }
    if (!env_has_key(out_env, n, "PATH") && n + 1 < max_env) {
        out_env[n++] = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    }
    if (!env_has_key(out_env, n, "HOME") && n + 1 < max_env) {
        out_env[n++] = (char *)(default_home_env != NULL ? default_home_env : "HOME=/root");
    }
    if (!env_has_key(out_env, n, "TERM") && n + 1 < max_env) {
        out_env[n++] = tty_mode ? "TERM=xterm-256color" : "TERM=vt100";
    }
    out_env[n] = NULL;
}

#define MAX_SUPP_GROUPS 64

struct resolved_user {
    bool active;
    uid_t uid;
    gid_t gid;
    gid_t supp[MAX_SUPP_GROUPS];
    size_t supp_count;
    char home[256];
};

static bool parse_u32_decimal(const char *s, unsigned long *out) {
    if (s == NULL || s[0] == '\0') {
        return false;
    }
    for (const char *p = s; *p != '\0'; p++) {
        if (!isdigit((unsigned char)*p)) {
            return false;
        }
    }
    char *end = NULL;
    errno = 0;
    unsigned long v = strtoul(s, &end, 10);
    if (errno != 0 || end == s || *end != '\0' || v > 0xFFFFFFFFUL) {
        return false;
    }
    *out = v;
    return true;
}

static bool lookup_passwd_entry(const char *want_name, bool by_uid, uid_t want_uid,
                                uid_t *out_uid, gid_t *out_gid,
                                char *out_name, size_t out_name_cap,
                                char *out_home, size_t out_home_cap) {
    FILE *f = fopen("/etc/passwd", "r");
    if (f == NULL) {
        return false;
    }
    char line[1024];
    bool found = false;
    while (fgets(line, sizeof(line), f) != NULL) {
        size_t len = strlen(line);
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0 || line[0] == '#') {
            continue;
        }
        char *fields[7];
        size_t nf = 0;
        char *p = line;
        fields[nf++] = p;
        while (*p != '\0' && nf < 7) {
            if (*p == ':') {
                *p = '\0';
                fields[nf++] = p + 1;
            }
            p++;
        }
        if (nf < 6) {
            continue;
        }
        unsigned long uid_val = 0;
        unsigned long gid_val = 0;
        if (!parse_u32_decimal(fields[2], &uid_val) || !parse_u32_decimal(fields[3], &gid_val)) {
            continue;
        }
        bool match = by_uid ? ((uid_t)uid_val == want_uid)
                            : (want_name != NULL && strcmp(fields[0], want_name) == 0);
        if (match) {
            *out_uid = (uid_t)uid_val;
            *out_gid = (gid_t)gid_val;
            if (out_name != NULL && out_name_cap > 0) {
                strncpy(out_name, fields[0], out_name_cap - 1);
                out_name[out_name_cap - 1] = '\0';
            }
            if (out_home != NULL && out_home_cap > 0) {
                strncpy(out_home, fields[5], out_home_cap - 1);
                out_home[out_home_cap - 1] = '\0';
            }
            found = true;
            break;
        }
    }
    fclose(f);
    return found;
}

static bool lookup_group_by_name(const char *want_name, gid_t *out_gid) {
    FILE *f = fopen("/etc/group", "r");
    if (f == NULL) {
        return false;
    }
    char line[1024];
    bool found = false;
    while (fgets(line, sizeof(line), f) != NULL) {
        size_t len = strlen(line);
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0 || line[0] == '#') {
            continue;
        }
        char *c1 = strchr(line, ':');
        if (c1 == NULL) continue;
        *c1 = '\0';
        char *c2 = strchr(c1 + 1, ':');
        if (c2 == NULL) continue;
        char *c3 = strchr(c2 + 1, ':');
        if (c3 != NULL) *c3 = '\0';
        if (strcmp(line, want_name) == 0) {
            unsigned long gval = 0;
            if (parse_u32_decimal(c2 + 1, &gval)) {
                *out_gid = (gid_t)gval;
                found = true;
            }
            break;
        }
    }
    fclose(f);
    return found;
}

static void collect_supp_groups(const char *username, gid_t primary_gid,
                                gid_t *supp, size_t *supp_count) {
    *supp_count = 0;
    if (username == NULL || username[0] == '\0') {
        return;
    }
    FILE *f = fopen("/etc/group", "r");
    if (f == NULL) {
        return;
    }
    char line[2048];
    while (fgets(line, sizeof(line), f) != NULL && *supp_count < MAX_SUPP_GROUPS) {
        size_t len = strlen(line);
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0 || line[0] == '#') continue;
        char *c1 = strchr(line, ':');
        if (c1 == NULL) continue;
        char *c2 = strchr(c1 + 1, ':');
        if (c2 == NULL) continue;
        char *c3 = strchr(c2 + 1, ':');
        if (c3 == NULL) continue;
        *c3 = '\0';
        unsigned long gval = 0;
        if (!parse_u32_decimal(c2 + 1, &gval)) continue;
        char *members = c3 + 1;
        while (*members != '\0') {
            char *comma = strchr(members, ',');
            if (comma != NULL) *comma = '\0';
            if (strcmp(members, username) == 0) {
                gid_t g = (gid_t)gval;
                if (g != primary_gid) {
                    bool dup = false;
                    for (size_t i = 0; i < *supp_count; i++) {
                        if (supp[i] == g) {
                            dup = true;
                            break;
                        }
                    }
                    if (!dup && *supp_count < MAX_SUPP_GROUPS) {
                        supp[(*supp_count)++] = g;
                    }
                }
                break;
            }
            if (comma == NULL) break;
            members = comma + 1;
        }
    }
    fclose(f);
}

static int resolve_user_spec(const char *spec, struct resolved_user *out) {
    memset(out, 0, sizeof(*out));
    if (spec == NULL || spec[0] == '\0') {
        return 0;
    }

    char user_part[128];
    char group_part[128];
    group_part[0] = '\0';
    const char *colon = strchr(spec, ':');
    if (colon != NULL) {
        size_t ulen = (size_t)(colon - spec);
        if (ulen >= sizeof(user_part) || strlen(colon + 1) >= sizeof(group_part)) {
            fprintf(stderr, "[WHPX-CTR-INIT] user spec too long: %s\n", spec);
            return -1;
        }
        memcpy(user_part, spec, ulen);
        user_part[ulen] = '\0';
        strcpy(group_part, colon + 1);
    } else {
        if (strlen(spec) >= sizeof(user_part)) {
            fprintf(stderr, "[WHPX-CTR-INIT] user spec too long: %s\n", spec);
            return -1;
        }
        strcpy(user_part, spec);
    }

    if (user_part[0] == '\0') {
        return 0;
    }

    char resolved_name[128];
    resolved_name[0] = '\0';
    unsigned long num_uid = 0;
    if (parse_u32_decimal(user_part, &num_uid)) {
        out->uid = (uid_t)num_uid;
        out->gid = 0;
        strcpy(out->home, "/");
        uid_t pw_uid = 0;
        gid_t pw_gid = 0;
        if (lookup_passwd_entry(NULL, true, out->uid, &pw_uid, &pw_gid,
                                resolved_name, sizeof(resolved_name),
                                out->home, sizeof(out->home))) {
            out->gid = pw_gid;
        }
    } else {
        if (!lookup_passwd_entry(user_part, false, 0, &out->uid, &out->gid,
                                 resolved_name, sizeof(resolved_name),
                                 out->home, sizeof(out->home))) {
            fprintf(stderr, "[WHPX-CTR-INIT] unknown user '%s' in /etc/passwd\n", user_part);
            return -1;
        }
    }

    if (group_part[0] != '\0') {
        unsigned long num_gid = 0;
        if (parse_u32_decimal(group_part, &num_gid)) {
            out->gid = (gid_t)num_gid;
        } else if (!lookup_group_by_name(group_part, &out->gid)) {
            fprintf(stderr, "[WHPX-CTR-INIT] unknown group '%s' in /etc/group\n", group_part);
            return -1;
        }
        out->supp_count = 0;
    } else {
        collect_supp_groups(resolved_name, out->gid, out->supp, &out->supp_count);
    }

    out->active = true;
    return 0;
}

static void build_argv(const struct init_cfg *cfg, const struct json_cfg *jcfg,
                       char **out_argv, size_t max_args) {
    size_t n = 0;
    if (cfg->sh_cmd != NULL) {
        out_argv[n++] = "/bin/sh";
        out_argv[n++] = "-c";
        out_argv[n++] = cfg->sh_cmd;
    } else if (cfg->hex_arg_count > 0) {
        for (size_t i = 0; i < cfg->hex_arg_count && n < max_args - 1; i++) {
            out_argv[n++] = cfg->hex_args[i];
        }
    } else {
        size_t file_argc = load_cmd_file(cfg->cmd_file, out_argv, max_args);
        if (file_argc > 0) {
            n = file_argc;
        } else {
            for (size_t i = 0; i < jcfg->entrypoint_count && n < max_args - 1; i++) {
                out_argv[n++] = jcfg->entrypoint[i];
            }
            for (size_t i = 0; i < jcfg->cmd_count && n < max_args - 1; i++) {
                out_argv[n++] = jcfg->cmd[i];
            }
        }
    }
    if (n == 0) {
        out_argv[n++] = "/bin/sh";
    }
    out_argv[n] = NULL;
}

static int run_container_exec(const struct init_cfg *cfg, const struct json_cfg *jcfg,
                              char **override_argv, char **override_env,
                              size_t override_env_count, const char *override_workdir,
                              bool tty_mode) {
    char *argv_buf[MAX_ARGS];
    char **argv = override_argv;
    char *envp[MAX_ENV + 4];
    memset(argv_buf, 0, sizeof(argv_buf));
    memset(envp, 0, sizeof(envp));

    const char *user_spec = (cfg->user_override[0] != '\0') ? cfg->user_override : jcfg->user;
    struct resolved_user ru;
    if (resolve_user_spec(user_spec, &ru) != 0) {
        return 126;
    }

    char default_home_env[300];
    if (ru.active && ru.home[0] != '\0') {
        snprintf(default_home_env, sizeof(default_home_env), "HOME=%s", ru.home);
    } else {
        strcpy(default_home_env, "HOME=/root");
    }

    if (argv == NULL) {
        build_argv(cfg, jcfg, argv_buf, MAX_ARGS);
        argv = argv_buf;
    }
    build_env_merged(cfg, jcfg, override_env, override_env_count, tty_mode,
                     default_home_env, envp, MAX_ENV + 4);

    for (size_t i = 0; envp[i] != NULL; i++) {
        if (strncmp(envp[i], "PATH=", 5) == 0) {
            (void)setenv("PATH", envp[i] + 5, 1);
            break;
        }
    }

    const char *wd = override_workdir;
    if (wd == NULL || wd[0] == '\0') {
        wd = cfg->workdir_override;
    }
    if (wd == NULL || wd[0] == '\0') {
        wd = jcfg->working_dir;
    }
    if (wd != NULL && wd[0] != '\0') {
        if (chdir(wd) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] chdir(%s) failed: %s\n", wd, strerror(errno));
        }
    }

    if (ru.active) {
        if (setgroups(ru.supp_count, ru.supp_count > 0 ? ru.supp : NULL) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] setgroups failed: %s\n", strerror(errno));
            return 126;
        }
        if (setgid(ru.gid) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] setgid(%u) failed: %s\n",
                    (unsigned)ru.gid, strerror(errno));
            return 126;
        }
        if (setuid(ru.uid) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] setuid(%u) failed: %s\n",
                    (unsigned)ru.uid, strerror(errno));
            return 126;
        }
    }

    execvpe(argv[0], argv, envp);
    fprintf(stderr, "[WHPX-CTR-INIT] execvpe(%s) failed: %s\n", argv[0], strerror(errno));
    return 127;
}

static int run_container(const struct init_cfg *cfg, const struct json_cfg *jcfg) {
    return run_container_exec(cfg, jcfg, NULL, NULL, 0, NULL, cfg->tty_enabled);
}

static ssize_t write_all_nonblock(int fd, const uint8_t *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, len - off);
        if (n < 0) {
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                struct pollfd pfd;
                pfd.fd = fd;
                pfd.events = POLLOUT;
                pfd.revents = 0;
                int prc = poll(&pfd, 1, 200);
                if (prc <= 0) {
                    return -1;
                }
                continue;
            }
            return -1;
        }
        off += (size_t)n;
    }
    return (ssize_t)off;
}

static const char RESIZE_OSC_PREFIX[] = "\x1b]9999;resize;";
#define RESIZE_OSC_PREFIX_LEN 14
#define RESIZE_OSC_BUF_MAX    64

struct resize_parser {
    uint8_t buf[RESIZE_OSC_BUF_MAX];
    size_t len;
};

static bool try_apply_resize_osc(const uint8_t *buf, size_t len, int pty_master) {
    /* buf starts with "\x1b]9999;resize;" and ends with '\x07' */
    if (len <= RESIZE_OSC_PREFIX_LEN + 1 || len >= RESIZE_OSC_BUF_MAX) {
        return false;
    }
    char body[RESIZE_OSC_BUF_MAX];
    size_t body_len = len - RESIZE_OSC_PREFIX_LEN - 1;
    memcpy(body, buf + RESIZE_OSC_PREFIX_LEN, body_len);
    body[body_len] = '\0';

    char *semi = strchr(body, ';');
    if (semi == NULL || semi == body || semi[1] == '\0') {
        return false;
    }
    *semi = '\0';
    char *end1 = NULL;
    char *end2 = NULL;
    unsigned long cols = strtoul(body, &end1, 10);
    unsigned long rows = strtoul(semi + 1, &end2, 10);
    if (end1 == body || *end1 != '\0' || end2 == semi + 1 || *end2 != '\0' ||
        cols < 1 || cols > 65535 || rows < 1 || rows > 65535) {
        return false;
    }

    struct winsize ws;
    memset(&ws, 0, sizeof(ws));
    ws.ws_col = (unsigned short)cols;
    ws.ws_row = (unsigned short)rows;
    (void)ioctl(pty_master, TIOCSWINSZ, &ws);
    return true;
}

static void feed_host_bytes_to_pty(struct resize_parser *rp, int pty_master,
                                   const uint8_t *data, size_t n) {
    uint8_t out_chunk[RELAY_BUF_SIZE];
    size_t out_len = 0;

    for (size_t i = 0; i < n; i++) {
        uint8_t b = data[i];
        if (rp->len == 0) {
            if (b == 0x1b) {
                rp->buf[rp->len++] = b;
            } else {
                out_chunk[out_len++] = b;
                if (out_len == sizeof(out_chunk)) {
                    (void)write_all_nonblock(pty_master, out_chunk, out_len);
                    out_len = 0;
                }
            }
            continue;
        }

        if (rp->len < RESIZE_OSC_PREFIX_LEN) {
            if (b == (uint8_t)RESIZE_OSC_PREFIX[rp->len]) {
                rp->buf[rp->len++] = b;
                continue;
            }
            /* Not our resize OSC: flush buffered bytes and re-process current byte */
            if (out_len > 0) {
                (void)write_all_nonblock(pty_master, out_chunk, out_len);
                out_len = 0;
            }
            (void)write_all_nonblock(pty_master, rp->buf, rp->len);
            rp->len = 0;
            if (b == 0x1b) {
                rp->buf[rp->len++] = b;
            } else {
                out_chunk[out_len++] = b;
            }
            continue;
        }

        /* Matched "\x1b]9999;resize;" prefix; collect digits and ';' until BEL (0x07) */
        if (b == 0x07) {
            rp->buf[rp->len++] = b;
            if (out_len > 0) {
                (void)write_all_nonblock(pty_master, out_chunk, out_len);
                out_len = 0;
            }
            if (!try_apply_resize_osc(rp->buf, rp->len, pty_master)) {
                (void)write_all_nonblock(pty_master, rp->buf, rp->len);
            }
            rp->len = 0;
        } else if ((b >= '0' && b <= '9') || b == ';') {
            if (rp->len + 2 < RESIZE_OSC_BUF_MAX) {
                rp->buf[rp->len++] = b;
            } else {
                if (out_len > 0) {
                    (void)write_all_nonblock(pty_master, out_chunk, out_len);
                    out_len = 0;
                }
                (void)write_all_nonblock(pty_master, rp->buf, rp->len);
                rp->len = 0;
                out_chunk[out_len++] = b;
            }
        } else {
            if (out_len > 0) {
                (void)write_all_nonblock(pty_master, out_chunk, out_len);
                out_len = 0;
            }
            (void)write_all_nonblock(pty_master, rp->buf, rp->len);
            rp->len = 0;
            if (b == 0x1b) {
                rp->buf[rp->len++] = b;
            } else {
                out_chunk[out_len++] = b;
            }
        }
    }

    if (out_len > 0) {
        (void)write_all_nonblock(pty_master, out_chunk, out_len);
    }
}

static int run_container_with_tty(const struct init_cfg *cfg, const struct json_cfg *jcfg) {
    int hvc_fd = open("/dev/hvc0", O_RDWR | O_NOCTTY);
    bool close_hvc = true;
    if (hvc_fd < 0) {
        hvc_fd = STDIN_FILENO;
        close_hvc = false;
    }

    struct termios orig_hvc;
    bool have_orig_hvc = (tcgetattr(hvc_fd, &orig_hvc) == 0);
    if (have_orig_hvc) {
        struct termios raw = orig_hvc;
        cfmakeraw(&raw);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        (void)tcsetattr(hvc_fd, TCSANOW, &raw);
    }

    int master_fd = open("/dev/ptmx", O_RDWR | O_NOCTTY);
    if (master_fd < 0) {
        master_fd = open("/dev/pts/ptmx", O_RDWR | O_NOCTTY);
    }
    if (master_fd < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] open(/dev/ptmx) failed: %s\n", strerror(errno));
        if (have_orig_hvc) {
            (void)tcsetattr(hvc_fd, TCSANOW, &orig_hvc);
        }
        if (close_hvc) {
            close(hvc_fd);
        }
        return 126;
    }

    int unlock = 0;
    if (ioctl(master_fd, TIOCSPTLCK, &unlock) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] TIOCSPTLCK failed: %s\n", strerror(errno));
        close(master_fd);
        if (have_orig_hvc) {
            (void)tcsetattr(hvc_fd, TCSANOW, &orig_hvc);
        }
        if (close_hvc) {
            close(hvc_fd);
        }
        return 126;
    }

    int ptn = 0;
    if (ioctl(master_fd, TIOCGPTN, &ptn) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] TIOCGPTN failed: %s\n", strerror(errno));
        close(master_fd);
        if (have_orig_hvc) {
            (void)tcsetattr(hvc_fd, TCSANOW, &orig_hvc);
        }
        if (close_hvc) {
            close(hvc_fd);
        }
        return 126;
    }

    char slave_path[64];
    snprintf(slave_path, sizeof(slave_path), "/dev/pts/%d", ptn);

    struct winsize ws;
    memset(&ws, 0, sizeof(ws));
    ws.ws_col = cfg->tty_cols > 0 ? cfg->tty_cols : 80;
    ws.ws_row = cfg->tty_rows > 0 ? cfg->tty_rows : 24;
    (void)ioctl(master_fd, TIOCSWINSZ, &ws);

    (void)signal(SIGPIPE, SIG_IGN);
    (void)signal(SIGINT, SIG_IGN);
    (void)signal(SIGQUIT, SIG_IGN);
    (void)signal(SIGTSTP, SIG_IGN);
    (void)signal(SIGWINCH, SIG_IGN);

    pid_t ctr_pid = fork();
    if (ctr_pid == 0) {
        close(master_fd);
        if (close_hvc) {
            close(hvc_fd);
        }
        (void)signal(SIGPIPE, SIG_DFL);
        (void)signal(SIGINT, SIG_DFL);
        (void)signal(SIGQUIT, SIG_DFL);
        (void)signal(SIGTSTP, SIG_DFL);
        (void)signal(SIGWINCH, SIG_DFL);

        if (setsid() < 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] setsid() failed: %s\n", strerror(errno));
        }
        int slave_fd = open(slave_path, O_RDWR);
        if (slave_fd < 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] open(%s) failed: %s\n", slave_path, strerror(errno));
            _exit(126);
        }
        if (ioctl(slave_fd, TIOCSCTTY, 0) != 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] TIOCSCTTY failed: %s\n", strerror(errno));
        }
        (void)ioctl(slave_fd, TIOCSWINSZ, &ws);
        (void)dup2(slave_fd, STDIN_FILENO);
        (void)dup2(slave_fd, STDOUT_FILENO);
        (void)dup2(slave_fd, STDERR_FILENO);
        if (slave_fd > STDERR_FILENO) {
            close(slave_fd);
        }
        _exit(run_container(cfg, jcfg));
    }

    if (ctr_pid < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] fork tty container failed: %s\n", strerror(errno));
        close(master_fd);
        if (have_orig_hvc) {
            (void)tcsetattr(hvc_fd, TCSANOW, &orig_hvc);
        }
        if (close_hvc) {
            close(hvc_fd);
        }
        return 126;
    }

    int fl_hvc = fcntl(hvc_fd, F_GETFL, 0);
    if (fl_hvc >= 0) {
        (void)fcntl(hvc_fd, F_SETFL, fl_hvc | O_NONBLOCK);
    }
    int fl_pty = fcntl(master_fd, F_GETFL, 0);
    if (fl_pty >= 0) {
        (void)fcntl(master_fd, F_SETFL, fl_pty | O_NONBLOCK);
    }

    uint8_t buf[RELAY_BUF_SIZE];
    struct resize_parser rp;
    memset(&rp, 0, sizeof(rp));
    int exit_code = 1;
    bool child_exited = false;
    bool master_eof = false;
    bool shutdown_term_sent = false;
    bool shutdown_kill_sent = false;
    uint64_t shutdown_start_ms = 0;
    int drain_ticks = 0;

    while (!child_exited || (!master_eof && drain_ticks < 4)) {
        if (g_shutdown_requested && !child_exited) {
            if (!shutdown_term_sent) {
                shutdown_term_sent = true;
                shutdown_start_ms = monotonic_ms();
                (void)kill(-ctr_pid, SIGTERM);
                (void)kill(ctr_pid, SIGTERM);
            } else if (!shutdown_kill_sent &&
                       monotonic_ms() - shutdown_start_ms >= 3500ULL) {
                shutdown_kill_sent = true;
                (void)kill(-ctr_pid, SIGKILL);
                (void)kill(ctr_pid, SIGKILL);
            }
        }
        struct pollfd fds[2];
        nfds_t nfds = 0;
        int idx_hvc = -1;
        int idx_pty = -1;

        if (!child_exited) {
            idx_hvc = (int)nfds;
            fds[nfds].fd = hvc_fd;
            fds[nfds].events = POLLIN;
            fds[nfds].revents = 0;
            nfds++;
        }
        if (!master_eof) {
            idx_pty = (int)nfds;
            fds[nfds].fd = master_fd;
            fds[nfds].events = POLLIN;
            fds[nfds].revents = 0;
            nfds++;
        }

        int rc = poll(fds, nfds, child_exited ? 15 : 25);
        if (rc < 0 && errno != EINTR) {
            break;
        }

        if (rc > 0 && idx_hvc >= 0 && (fds[idx_hvc].revents & POLLIN)) {
            for (;;) {
                ssize_t n = read(hvc_fd, buf, sizeof(buf));
                if (n > 0) {
                    feed_host_bytes_to_pty(&rp, master_fd, buf, (size_t)n);
                } else {
                    break;
                }
            }
        }

        if (rc > 0 && idx_pty >= 0 && (fds[idx_pty].revents & (POLLIN | POLLHUP | POLLERR))) {
            for (;;) {
                ssize_t n = read(master_fd, buf, sizeof(buf));
                if (n > 0) {
                    (void)write_all_nonblock(hvc_fd, buf, (size_t)n);
                } else if (n == 0 || (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
                    master_eof = true;
                    break;
                } else {
                    break;
                }
            }
        }

        if (child_exited && rc == 0) {
            drain_ticks++;
        }

        if (!child_exited) {
            for (;;) {
                int status = 0;
                pid_t w = waitpid(-1, &status, WNOHANG);
                if (w <= 0) {
                    break;
                }
                if (w == ctr_pid) {
                    if (WIFEXITED(status)) {
                        exit_code = WEXITSTATUS(status);
                    } else if (WIFSIGNALED(status)) {
                        exit_code = g_shutdown_requested ? 0 : (128 + WTERMSIG(status));
                    } else {
                        exit_code = 1;
                    }
                    child_exited = true;
                }
            }
        }
    }

    close(master_fd);
    if (have_orig_hvc) {
        (void)tcsetattr(hvc_fd, TCSANOW, &orig_hvc);
    }
    if (fl_hvc >= 0) {
        (void)fcntl(hvc_fd, F_SETFL, fl_hvc);
    }
    if (close_hvc) {
        close(hvc_fd);
    }
    return exit_code;
}

/* ---- Loopback TCP Exec Agent (WHPX-EXEC/1) ---- */

static bool constant_time_streq(const char *a, const char *b) {
    size_t la = strlen(a);
    size_t lb = strlen(b);
    size_t diff = la ^ lb;
    size_t m = la < lb ? la : lb;
    for (size_t i = 0; i < m; i++) {
        diff |= (size_t)((unsigned char)a[i] ^ (unsigned char)b[i]);
    }
    return diff == 0 && la > 0;
}

static ssize_t read_exact(int fd, uint8_t *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t n = read(fd, buf + off, len - off);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) {
            return (ssize_t)off;
        }
        off += (size_t)n;
    }
    return (ssize_t)off;
}

static int read_header_line(int fd, char *buf, size_t cap) {
    size_t len = 0;
    while (len + 1 < cap) {
        char ch = 0;
        ssize_t n = read(fd, &ch, 1);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) {
            break;
        }
        if (ch == '\n') {
            if (len > 0 && buf[len - 1] == '\r') {
                len--;
            }
            buf[len] = '\0';
            return 1;
        }
        buf[len++] = ch;
    }
    buf[len] = '\0';
    return len > 0 ? 1 : 0;
}

static int send_exec_output_frame(int sock, const uint8_t *data, size_t len) {
    if (len == 0) {
        return 0;
    }
    uint8_t hdr[5];
    hdr[0] = 0x01;
    uint32_t be_len = htonl((uint32_t)len);
    memcpy(hdr + 1, &be_len, 4);
    if (write_all(sock, hdr, sizeof(hdr)) < 0) {
        return -1;
    }
    if (write_all(sock, data, len) < 0) {
        return -1;
    }
    return 0;
}

static void send_exec_exit_frame(int sock, int exit_code) {
    uint8_t frame[5];
    frame[0] = 0x04;
    uint32_t be_code = htonl((uint32_t)exit_code);
    memcpy(frame + 1, &be_code, 4);
    (void)write_all(sock, frame, sizeof(frame));
}

static bool proc_net_tcp_has_listen_port(const char *path, uint16_t port) {
    FILE *f = fopen(path, "r");
    if (f == NULL) {
        return false;
    }
    char line[512];
    bool found = false;
    /* Skip header line */
    if (fgets(line, sizeof(line), f) != NULL) {
        while (fgets(line, sizeof(line), f) != NULL) {
            char local_addr[64];
            char rem_addr[64];
            unsigned int state = 0;
            if (sscanf(line, " %*u: %63s %63s %x", local_addr, rem_addr, &state) == 3) {
                if (state != 0x0AU) { /* 0x0A = TCP_LISTEN */
                    continue;
                }
                const char *colon = strchr(local_addr, ':');
                if (colon != NULL) {
                    unsigned long lport = strtoul(colon + 1, NULL, 16);
                    if (lport == (unsigned long)port) {
                        found = true;
                        break;
                    }
                }
            }
        }
    }
    fclose(f);
    return found;
}

static bool guest_tcp_port_is_listening(uint16_t port) {
    return proc_net_tcp_has_listen_port("/proc/net/tcp", port) ||
           proc_net_tcp_has_listen_port("/proc/net/tcp6", port);
}

static void handle_exec_client(int cli, const struct init_cfg *cfg, const struct json_cfg *jcfg) {
    (void)signal(SIGPIPE, SIG_IGN);
    (void)signal(SIGCHLD, SIG_DFL);
    int one = 1;
    (void)setsockopt(cli, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));

    char line[4096];
    if (read_header_line(cli, line, sizeof(line)) <= 0) {
        const char *err = "ERR bad_request\n";
        (void)write_all(cli, (const uint8_t *)err, strlen(err));
        close(cli);
        return;
    }

    if (strncmp(line, "CHECK_PORT ", 11) == 0) {
        const char *rest = line + 11;
        const char *sp = strchr(rest, ' ');
        if (sp == NULL || sp == rest || sp[1] == '\0') {
            const char *err = "ERR bad_request\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        size_t tlen = (size_t)(sp - rest);
        char req_tok[128];
        if (tlen >= sizeof(req_tok)) {
            const char *err = "ERR unauthorized\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        memcpy(req_tok, rest, tlen);
        req_tok[tlen] = '\0';
        if (!constant_time_streq(req_tok, cfg->exec_token)) {
            const char *err = "ERR unauthorized\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        char *end = NULL;
        unsigned long port = strtoul(sp + 1, &end, 10);
        if (end == sp + 1 || *end != '\0' || port == 0 || port > 65535) {
            const char *err = "ERR bad_request\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        const char *reply = guest_tcp_port_is_listening((uint16_t)port) ? "OK\n" : "WAIT\n";
        (void)write_all(cli, (const uint8_t *)reply, strlen(reply));
        (void)shutdown(cli, SHUT_WR);
        close(cli);
        return;
    }

    if (strncmp(line, "SHUTDOWN ", 9) == 0) {
        const char *req_tok = line + 9;
        if (!constant_time_streq(req_tok, cfg->exec_token)) {
            const char *err = "ERR unauthorized\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        const char *ok = "OK\n";
        (void)write_all(cli, (const uint8_t *)ok, strlen(ok));
        (void)shutdown(cli, SHUT_WR);
        close(cli);
        usleep(5000);
        (void)kill(1, SIGUSR1);
        return;
    }

    if (strcmp(line, "WHPX-EXEC/1") != 0) {
        const char *err = "ERR bad_request\n";
        (void)write_all(cli, (const uint8_t *)err, strlen(err));
        close(cli);
        return;
    }

    char token[128];
    token[0] = '\0';
    bool tty_mode = false;
    bool stdin_open = true;
    uint16_t cols = 80;
    uint16_t rows = 24;
    char *workdir = NULL;
    char *exec_env[MAX_ENV];
    size_t exec_env_count = 0;
    char *exec_argv[MAX_ARGS];
    size_t exec_argc = 0;
    memset(exec_env, 0, sizeof(exec_env));
    memset(exec_argv, 0, sizeof(exec_argv));

    bool got_end = false;
    for (int lines = 0; lines < 256; lines++) {
        if (read_header_line(cli, line, sizeof(line)) <= 0) {
            break;
        }
        if (strcmp(line, "END") == 0) {
            got_end = true;
            break;
        }
        if (strncmp(line, "TOKEN ", 6) == 0) {
            strncpy(token, line + 6, sizeof(token) - 1);
            token[sizeof(token) - 1] = '\0';
        } else if (strcmp(line, "TTY 1") == 0) {
            tty_mode = true;
        } else if (strcmp(line, "STDIN 0") == 0) {
            stdin_open = false;
        } else if (strncmp(line, "COLS ", 5) == 0) {
            unsigned long v = strtoul(line + 5, NULL, 10);
            if (v >= 1 && v <= 65535) cols = (uint16_t)v;
        } else if (strncmp(line, "ROWS ", 5) == 0) {
            unsigned long v = strtoul(line + 5, NULL, 10);
            if (v >= 1 && v <= 65535) rows = (uint16_t)v;
        } else if (strncmp(line, "WORKDIR ", 8) == 0) {
            char *dec = decode_base64(line + 8);
            if (dec != NULL) {
                free(workdir);
                workdir = dec;
            }
        } else if (strncmp(line, "ENV ", 4) == 0) {
            if (exec_env_count < MAX_ENV - 4) {
                char *dec = decode_base64(line + 4);
                if (dec != NULL) {
                    exec_env[exec_env_count++] = dec;
                }
            }
        } else if (strncmp(line, "ARG ", 4) == 0) {
            if (exec_argc < MAX_ARGS - 1) {
                char *dec = decode_base64(line + 4);
                if (dec != NULL) {
                    exec_argv[exec_argc++] = dec;
                }
            }
        }
    }

    if (!got_end || !constant_time_streq(token, cfg->exec_token)) {
        const char *err = "ERR unauthorized\n";
        (void)write_all(cli, (const uint8_t *)err, strlen(err));
        close(cli);
        return;
    }
    if (exec_argc == 0) {
        const char *err = "ERR bad_request\n";
        (void)write_all(cli, (const uint8_t *)err, strlen(err));
        close(cli);
        return;
    }
    exec_argv[exec_argc] = NULL;

    int in_fd = -1;
    int out_fd = -1;
    int pty_master = -1;
    pid_t child_pid = -1;

    if (tty_mode) {
        pty_master = open("/dev/ptmx", O_RDWR | O_NOCTTY);
        if (pty_master < 0) {
            pty_master = open("/dev/pts/ptmx", O_RDWR | O_NOCTTY);
        }
        int unlock = 0;
        int ptn = 0;
        if (pty_master < 0 ||
            ioctl(pty_master, TIOCSPTLCK, &unlock) != 0 ||
            ioctl(pty_master, TIOCGPTN, &ptn) != 0) {
            if (pty_master >= 0) close(pty_master);
            const char *err = "ERR pty_failed\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        struct winsize ws;
        memset(&ws, 0, sizeof(ws));
        ws.ws_col = cols;
        ws.ws_row = rows;
        (void)ioctl(pty_master, TIOCSWINSZ, &ws);

        char slave_path[64];
        snprintf(slave_path, sizeof(slave_path), "/dev/pts/%d", ptn);

        child_pid = fork();
        if (child_pid == 0) {
            close(cli);
            close(pty_master);
            (void)signal(SIGPIPE, SIG_DFL);
            (void)setsid();
            int slave_fd = open(slave_path, O_RDWR);
            if (slave_fd < 0) _exit(126);
            (void)ioctl(slave_fd, TIOCSCTTY, 0);
            (void)ioctl(slave_fd, TIOCSWINSZ, &ws);
            (void)dup2(slave_fd, STDIN_FILENO);
            (void)dup2(slave_fd, STDOUT_FILENO);
            (void)dup2(slave_fd, STDERR_FILENO);
            if (slave_fd > STDERR_FILENO) close(slave_fd);
            _exit(run_container_exec(cfg, jcfg, exec_argv, exec_env, exec_env_count,
                                     workdir, true));
        }
        in_fd = pty_master;
        out_fd = pty_master;
    } else {
        int stdin_pipe[2] = { -1, -1 };
        int out_pipe[2] = { -1, -1 };
        if (pipe(stdin_pipe) != 0 || pipe(out_pipe) != 0) {
            if (stdin_pipe[0] >= 0) { close(stdin_pipe[0]); close(stdin_pipe[1]); }
            if (out_pipe[0] >= 0) { close(out_pipe[0]); close(out_pipe[1]); }
            const char *err = "ERR pipe_failed\n";
            (void)write_all(cli, (const uint8_t *)err, strlen(err));
            close(cli);
            return;
        }
        child_pid = fork();
        if (child_pid == 0) {
            close(cli);
            close(stdin_pipe[1]);
            close(out_pipe[0]);
            (void)signal(SIGPIPE, SIG_DFL);
            (void)dup2(stdin_pipe[0], STDIN_FILENO);
            (void)dup2(out_pipe[1], STDOUT_FILENO);
            (void)dup2(out_pipe[1], STDERR_FILENO);
            close(stdin_pipe[0]);
            close(out_pipe[1]);
            _exit(run_container_exec(cfg, jcfg, exec_argv, exec_env, exec_env_count,
                                     workdir, false));
        }
        close(stdin_pipe[0]);
        close(out_pipe[1]);
        if (!stdin_open) {
            close(stdin_pipe[1]);
            in_fd = -1;
        } else {
            in_fd = stdin_pipe[1];
        }
        out_fd = out_pipe[0];
    }

    if (child_pid < 0) {
        const char *err = "ERR fork_failed\n";
        (void)write_all(cli, (const uint8_t *)err, strlen(err));
        if (pty_master >= 0) {
            close(pty_master);
        } else {
            if (in_fd >= 0) close(in_fd);
            if (out_fd >= 0) close(out_fd);
        }
        close(cli);
        return;
    }

    const char *ok_line = "OK\n";
    if (write_all(cli, (const uint8_t *)ok_line, strlen(ok_line)) < 0) {
        (void)kill(child_pid, SIGKILL);
    }

    bool sock_open = true;
    bool out_open = true;
    uint8_t buf[RELAY_BUF_SIZE];

    while (out_open) {
        struct pollfd fds[2];
        nfds_t nfds = 0;
        int idx_out = -1;
        int idx_cli = -1;

        idx_out = (int)nfds;
        fds[nfds].fd = out_fd;
        fds[nfds].events = POLLIN;
        fds[nfds].revents = 0;
        nfds++;

        if (sock_open) {
            idx_cli = (int)nfds;
            fds[nfds].fd = cli;
            fds[nfds].events = POLLIN;
            fds[nfds].revents = 0;
            nfds++;
        }

        int rc = poll(fds, nfds, 50);
        if (rc < 0) {
            if (errno == EINTR) continue;
            break;
        }

        if (rc > 0 && idx_out >= 0 && (fds[idx_out].revents & (POLLIN | POLLHUP | POLLERR))) {
            ssize_t n = read(out_fd, buf, sizeof(buf));
            if (n > 0) {
                if (send_exec_output_frame(cli, buf, (size_t)n) < 0) {
                    break;
                }
            } else if (n == 0 || (n < 0 && errno != EINTR && errno != EAGAIN)) {
                out_open = false;
            }
        }

        if (rc > 0 && idx_cli >= 0 && (fds[idx_cli].revents & (POLLIN | POLLHUP | POLLERR))) {
            uint8_t tag = 0;
            ssize_t r = read_exact(cli, &tag, 1);
            if (r <= 0) {
                sock_open = false;
                if (pty_master < 0 && in_fd >= 0) {
                    close(in_fd);
                    in_fd = -1;
                }
            } else if (tag == 0x01) {
                uint8_t len_be[4];
                if (read_exact(cli, len_be, 4) != 4) {
                    sock_open = false;
                } else {
                    uint32_t plen = 0;
                    memcpy(&plen, len_be, 4);
                    plen = ntohl(plen);
                    size_t rem = plen;
                    while (rem > 0) {
                        size_t chunk = rem < sizeof(buf) ? rem : sizeof(buf);
                        ssize_t got = read_exact(cli, buf, chunk);
                        if (got <= 0) {
                            sock_open = false;
                            break;
                        }
                        if (in_fd >= 0) {
                            (void)write_all(in_fd, buf, (size_t)got);
                        }
                        rem -= (size_t)got;
                    }
                }
            } else if (tag == 0x02) {
                uint8_t sz[4];
                if (read_exact(cli, sz, 4) == 4 && pty_master >= 0) {
                    struct winsize ws;
                    memset(&ws, 0, sizeof(ws));
                    ws.ws_col = (unsigned short)(((unsigned short)sz[0] << 8) | sz[1]);
                    ws.ws_row = (unsigned short)(((unsigned short)sz[2] << 8) | sz[3]);
                    (void)ioctl(pty_master, TIOCSWINSZ, &ws);
                }
            } else if (tag == 0x03) {
                sock_open = false;
                if (pty_master < 0 && in_fd >= 0) {
                    close(in_fd);
                    in_fd = -1;
                }
            }
        }
    }

    if (pty_master >= 0) {
        close(pty_master);
    } else {
        if (in_fd >= 0) close(in_fd);
        if (out_fd >= 0) close(out_fd);
    }

    int status = 0;
    int exit_code = 1;
    while (waitpid(child_pid, &status, 0) < 0) {
        if (errno != EINTR) break;
    }
    if (WIFEXITED(status)) {
        exit_code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        exit_code = 128 + WTERMSIG(status);
    }

    send_exec_exit_frame(cli, exit_code);
    (void)shutdown(cli, SHUT_WR);
    close(cli);
}

static void run_exec_agent(const struct init_cfg *cfg, const struct json_cfg *jcfg) {
    (void)setpgid(0, 0);
    (void)signal(SIGCHLD, SIG_IGN);
    (void)signal(SIGPIPE, SIG_IGN);
    (void)signal(SIGUSR1, SIG_IGN);

    int srv = socket(AF_INET, SOCK_STREAM, 0);
    if (srv < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] exec socket failed: %s\n", strerror(errno));
        _exit(1);
    }
    int one = 1;
    (void)setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_ANY);
    addr.sin_port = htons(cfg->exec_port);

    if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] exec bind(port=%u) failed: %s\n",
                (unsigned)cfg->exec_port, strerror(errno));
        close(srv);
        _exit(1);
    }
    if (listen(srv, 16) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] exec listen(port=%u) failed: %s\n",
                (unsigned)cfg->exec_port, strerror(errno));
        close(srv);
        _exit(1);
    }

    fprintf(stderr, "[WHPX-CTR-INIT] exec agent listening on 0.0.0.0:%u\n",
            (unsigned)cfg->exec_port);

    for (;;) {
        int cli = accept(srv, NULL, NULL);
        if (cli < 0) {
            if (errno == EINTR) continue;
            break;
        }
        pid_t wpid = fork();
        if (wpid == 0) {
            close(srv);
            handle_exec_client(cli, cfg, jcfg);
            _exit(0);
        }
        close(cli);
    }
    close(srv);
    _exit(0);
}

/* ---- Overlayfs Upperdir -> POSIX Tar Exporter (for `whpx-ctr build`) ---- */

static void tar_write_octal(char *dst, size_t width, unsigned long long val) {
    if (width == 0) {
        return;
    }
    dst[width - 1] = '\0';
    for (size_t i = width - 1; i > 0; i--) {
        dst[i - 1] = (char)('0' + (val & 7ULL));
        val >>= 3;
    }
}

static int tar_write_header_block(int tar_fd, const char *name, char typeflag,
                                  mode_t mode, uid_t uid, gid_t gid,
                                  unsigned long long size, time_t mtime,
                                  const char *linkname) {
    uint8_t blk[512];
    memset(blk, 0, sizeof(blk));

    if (strlen(name) > 100) {
        /* Write GNU LongName ('L') header + padded path first */
        size_t nlen = strlen(name) + 1;
        if (tar_write_header_block(tar_fd, "././@LongLink", 'L', 0644, 0, 0,
                                   (unsigned long long)nlen, 0, "") != 0) {
            return -1;
        }
        if (write_all(tar_fd, (const uint8_t *)name, nlen) < 0) {
            return -1;
        }
        size_t rem = nlen % 512;
        if (rem != 0) {
            uint8_t pad[512];
            memset(pad, 0, sizeof(pad));
            if (write_all(tar_fd, pad, 512 - rem) < 0) {
                return -1;
            }
        }
    }
    if (linkname != NULL && strlen(linkname) > 100) {
        size_t llen = strlen(linkname) + 1;
        if (tar_write_header_block(tar_fd, "././@LongLink", 'K', 0644, 0, 0,
                                   (unsigned long long)llen, 0, "") != 0) {
            return -1;
        }
        if (write_all(tar_fd, (const uint8_t *)linkname, llen) < 0) {
            return -1;
        }
        size_t rem = llen % 512;
        if (rem != 0) {
            uint8_t pad[512];
            memset(pad, 0, sizeof(pad));
            if (write_all(tar_fd, pad, 512 - rem) < 0) {
                return -1;
            }
        }
    }

    strncpy((char *)blk, name, 100);
    tar_write_octal((char *)(blk + 100), 8, (unsigned long long)(mode & 07777));
    tar_write_octal((char *)(blk + 108), 8, (unsigned long long)uid);
    tar_write_octal((char *)(blk + 116), 8, (unsigned long long)gid);
    tar_write_octal((char *)(blk + 124), 12, size);
    tar_write_octal((char *)(blk + 136), 12, (unsigned long long)(mtime > 0 ? mtime : 0));
    memset(blk + 148, ' ', 8);
    blk[156] = (uint8_t)typeflag;
    if (linkname != NULL && linkname[0] != '\0') {
        strncpy((char *)(blk + 157), linkname, 100);
    }
    memcpy(blk + 257, "ustar", 6);
    memcpy(blk + 263, "00", 2);

    unsigned int sum = 0;
    for (size_t i = 0; i < 512; i++) {
        sum += blk[i];
    }
    snprintf((char *)(blk + 148), 7, "%06o", sum);
    blk[154] = '\0';
    blk[155] = ' ';

    return write_all(tar_fd, blk, sizeof(blk)) < 0 ? -1 : 0;
}

static int export_dir_recursive(int dir_fd, const char *prefix, int tar_fd, int depth) {
    if (depth > 64) {
        return 0;
    }
    int dup_fd = dup(dir_fd);
    if (dup_fd < 0) {
        return -1;
    }
    (void)lseek(dup_fd, 0, SEEK_SET);
    DIR *d = fdopendir(dup_fd);
    if (d == NULL) {
        close(dup_fd);
        return -1;
    }

    struct dirent *de;
    while ((de = readdir(d)) != NULL) {
        if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0) {
            continue;
        }
        char rel[2048];
        if (prefix[0] == '\0') {
            snprintf(rel, sizeof(rel), "%s", de->d_name);
        } else {
            snprintf(rel, sizeof(rel), "%s/%s", prefix, de->d_name);
        }

        struct stat st;
        if (fstatat(dir_fd, de->d_name, &st, AT_SYMLINK_NOFOLLOW) != 0) {
            continue;
        }

        /* Overlayfs whiteout: char device 0:0 -> OCI `.wh.<name>` */
        if (S_ISCHR(st.st_mode) && st.st_rdev == 0) {
            char wh[2048];
            if (prefix[0] == '\0') {
                snprintf(wh, sizeof(wh), ".wh.%s", de->d_name);
            } else {
                snprintf(wh, sizeof(wh), "%s/.wh.%s", prefix, de->d_name);
            }
            (void)tar_write_header_block(tar_fd, wh, '0', 0644, 0, 0, 0, st.st_mtime, "");
            continue;
        }

        if (S_ISDIR(st.st_mode)) {
            char dname[2050];
            snprintf(dname, sizeof(dname), "%s/", rel);
            if (tar_write_header_block(tar_fd, dname, '5', st.st_mode, st.st_uid,
                                       st.st_gid, 0, st.st_mtime, "") != 0) {
                closedir(d);
                return -1;
            }
            int sub_fd = openat(dir_fd, de->d_name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
            if (sub_fd >= 0) {
                char opq[8];
                ssize_t xlen = fgetxattr(sub_fd, "trusted.overlay.opaque", opq, sizeof(opq) - 1);
                if (xlen > 0 && opq[0] == 'y') {
                    char opq_path[2064];
                    snprintf(opq_path, sizeof(opq_path), "%s/.wh..wh..opq", rel);
                    (void)tar_write_header_block(tar_fd, opq_path, '0', 0644, 0, 0, 0,
                                                 st.st_mtime, "");
                }
                int rc = export_dir_recursive(sub_fd, rel, tar_fd, depth + 1);
                close(sub_fd);
                if (rc != 0) {
                    closedir(d);
                    return -1;
                }
            }
        } else if (S_ISLNK(st.st_mode)) {
            char target[2048];
            ssize_t tlen = readlinkat(dir_fd, de->d_name, target, sizeof(target) - 1);
            if (tlen >= 0) {
                target[tlen] = '\0';
                if (tar_write_header_block(tar_fd, rel, '2', st.st_mode, st.st_uid,
                                           st.st_gid, 0, st.st_mtime, target) != 0) {
                    closedir(d);
                    return -1;
                }
            }
        } else if (S_ISREG(st.st_mode)) {
            int ffd = openat(dir_fd, de->d_name, O_RDONLY | O_NOFOLLOW);
            if (ffd < 0) {
                continue;
            }
            unsigned long long fsize = (unsigned long long)st.st_size;
            if (tar_write_header_block(tar_fd, rel, '0', st.st_mode, st.st_uid,
                                       st.st_gid, fsize, st.st_mtime, "") != 0) {
                close(ffd);
                closedir(d);
                return -1;
            }
            uint8_t io_buf[RELAY_BUF_SIZE];
            unsigned long long remaining = fsize;
            while (remaining > 0) {
                size_t want = remaining < sizeof(io_buf) ? (size_t)remaining : sizeof(io_buf);
                ssize_t n = read(ffd, io_buf, want);
                if (n < 0) {
                    if (errno == EINTR) continue;
                    break;
                }
                if (n == 0) {
                    memset(io_buf, 0, want);
                    n = (ssize_t)want;
                }
                if (write_all(tar_fd, io_buf, (size_t)n) < 0) {
                    close(ffd);
                    closedir(d);
                    return -1;
                }
                remaining -= (unsigned long long)n;
            }
            close(ffd);
            size_t rem = (size_t)(fsize % 512);
            if (rem != 0) {
                uint8_t pad[512];
                memset(pad, 0, sizeof(pad));
                if (write_all(tar_fd, pad, 512 - rem) < 0) {
                    closedir(d);
                    return -1;
                }
            }
        }
    }

    closedir(d);
    return 0;
}

static void export_upperdir_to_tar(int upper_fd, int export_dir_fd) {
    if (upper_fd < 0 || export_dir_fd < 0) {
        return;
    }
    int tar_fd = openat(export_dir_fd, "layer.tar", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (tar_fd < 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] openat(layer.tar) failed: %s\n", strerror(errno));
        return;
    }
    if (export_dir_recursive(upper_fd, "", tar_fd, 0) == 0) {
        uint8_t eof_zeros[1024];
        memset(eof_zeros, 0, sizeof(eof_zeros));
        (void)write_all(tar_fd, eof_zeros, sizeof(eof_zeros));
        (void)fsync(tar_fd);
    } else {
        fprintf(stderr, "[WHPX-CTR-INIT] overlay upperdir export failed\n");
    }
    close(tar_fd);
}

int main(void) {
    struct init_cfg cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.tty_cols = 80;
    cfg.tty_rows = 24;
    cfg.mesh_vsock_port = DEFAULT_MESH_VSOCK_PORT;

    struct sigaction sa_usr1;
    memset(&sa_usr1, 0, sizeof(sa_usr1));
    sa_usr1.sa_handler = handle_shutdown_signal;
    sigemptyset(&sa_usr1.sa_mask);
    sa_usr1.sa_flags = 0;
    (void)sigaction(SIGUSR1, &sa_usr1, NULL);

    if (setup_base_mounts() != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] base mount setup failed\n");
    }

    parse_cmdline(&cfg);

    int upper_fd = -1;
    int export_fd = -1;
    if (setup_overlay_and_chroot(&cfg, &upper_fd, &export_fd) != 0) {
        fprintf(stderr, "[WHPX-CTR-INIT] continuing without overlay chroot\n");
    }

    mount_virtiofs_shares(&cfg);

    struct json_cfg jcfg;
    load_json_config(&jcfg);

    struct resolved_user vol_user;
    memset(&vol_user, 0, sizeof(vol_user));
    const char *vol_user_spec = (cfg.user_override[0] != '\0') ? cfg.user_override : jcfg.user;
    if (vol_user_spec != NULL && vol_user_spec[0] != '\0') {
        (void)resolve_user_spec(vol_user_spec, &vol_user);
    }

    mount_block_volumes(&cfg, vol_user.active, vol_user.uid, vol_user.gid);
    setup_loopback();
    write_hosts_entries(&cfg);

    if (cfg.net_enabled) {
        setup_network(&cfg);
    }

    pid_t fwd_pids[MAX_FWDS];
    size_t fwd_count = start_vsock_forwarders(&cfg, fwd_pids);

    pid_t mesh_pids[MAX_MESH_OUT];
    size_t mesh_count = start_mesh_out_forwarders(&cfg, mesh_pids);

    pid_t exec_pid = -1;
    if (cfg.exec_port > 0 && cfg.exec_token[0] != '\0') {
        exec_pid = fork();
        if (exec_pid == 0) {
            run_exec_agent(&cfg, &jcfg);
            _exit(1);
        }
    }

    int exit_code = 1;
    if (cfg.tty_enabled) {
        exit_code = run_container_with_tty(&cfg, &jcfg);
    } else {
        pid_t ctr_pid = fork();
        if (ctr_pid == 0) {
            (void)signal(SIGUSR1, SIG_DFL);
            (void)setpgid(0, 0);
            _exit(run_container(&cfg, &jcfg));
        } else if (ctr_pid < 0) {
            fprintf(stderr, "[WHPX-CTR-INIT] fork container failed: %s\n", strerror(errno));
            exit_code = 126;
        } else {
            (void)setpgid(ctr_pid, ctr_pid);
            bool ctr_done = false;
            bool term_sent = false;
            for (;;) {
                if (g_shutdown_requested && !term_sent) {
                    term_sent = true;
                    (void)kill(-ctr_pid, SIGTERM);
                    (void)kill(ctr_pid, SIGTERM);
                    uint64_t deadline = monotonic_ms() + 3500ULL;
                    while (monotonic_ms() < deadline) {
                        int st = 0;
                        pid_t wp = waitpid(ctr_pid, &st, WNOHANG);
                        if (wp == ctr_pid) {
                            exit_code = WIFEXITED(st) ? WEXITSTATUS(st) : 0;
                            ctr_done = true;
                            break;
                        }
                        if (wp < 0 && errno == ECHILD) {
                            exit_code = 0;
                            ctr_done = true;
                            break;
                        }
                        usleep(10000);
                    }
                    if (!ctr_done) {
                        (void)kill(-ctr_pid, SIGKILL);
                        (void)kill(ctr_pid, SIGKILL);
                        uint64_t kill_deadline = monotonic_ms() + 500ULL;
                        while (monotonic_ms() < kill_deadline) {
                            int st = 0;
                            pid_t wp = waitpid(ctr_pid, &st, WNOHANG);
                            if (wp == ctr_pid || (wp < 0 && errno == ECHILD)) {
                                break;
                            }
                            usleep(10000);
                        }
                        exit_code = 0;
                        ctr_done = true;
                    }
                    break;
                }
                int status = 0;
                pid_t w = waitpid(-1, &status, 0);
                if (w < 0) {
                    if (errno == EINTR) continue;
                    break;
                }
                if (w == ctr_pid) {
                    if (WIFEXITED(status)) {
                        exit_code = WEXITSTATUS(status);
                    } else if (WIFSIGNALED(status)) {
                        exit_code = g_shutdown_requested ? 0 : (128 + WTERMSIG(status));
                    } else {
                        exit_code = 1;
                    }
                    break;
                }
            }
        }
    }

    if (exit_code == 0 && upper_fd >= 0 && export_fd >= 0) {
        export_upperdir_to_tar(upper_fd, export_fd);
    }
    if (upper_fd >= 0) close(upper_fd);
    if (export_fd >= 0) close(export_fd);

    if (exec_pid > 0) {
        (void)kill(-exec_pid, SIGTERM);
        (void)kill(exec_pid, SIGTERM);
    }
    for (size_t i = 0; i < fwd_count; i++) {
        (void)kill(-fwd_pids[i], SIGTERM);
        (void)kill(fwd_pids[i], SIGTERM);
    }
    for (size_t i = 0; i < mesh_count; i++) {
        (void)kill(-mesh_pids[i], SIGTERM);
        (void)kill(mesh_pids[i], SIGTERM);
    }
    usleep(10000);
    if (exec_pid > 0) {
        (void)kill(-exec_pid, SIGKILL);
        (void)kill(exec_pid, SIGKILL);
    }
    for (size_t i = 0; i < fwd_count; i++) {
        (void)kill(-fwd_pids[i], SIGKILL);
        (void)kill(fwd_pids[i], SIGKILL);
    }
    for (size_t i = 0; i < mesh_count; i++) {
        (void)kill(-mesh_pids[i], SIGKILL);
        (void)kill(mesh_pids[i], SIGKILL);
    }
    while (waitpid(-1, NULL, WNOHANG) > 0) {
    }

    unmount_block_volumes(&cfg);
    sync();
    printf("\n[WHPX-CTR-EXIT] code=%d\n", exit_code);
    fflush(stdout);
    fflush(stderr);
    (void)tcdrain(STDOUT_FILENO);
    usleep(50000);

    (void)reboot(LINUX_REBOOT_CMD_RESTART);
    for (;;) {
        pause();
    }
    return 0;
}
