#include <string.h>
#include <sys/stat.h>

#define FN(name) extern void name(void);
#define PLPGSQL(X) \
    X(plpgsql_Pg_magic_func) X(plpgsql__PG_init) \
    X(plpgsql_call_handler) X(pg_finfo_plpgsql_call_handler) \
    X(plpgsql_inline_handler) X(pg_finfo_plpgsql_inline_handler) \
    X(plpgsql_validator) X(pg_finfo_plpgsql_validator)
#define SNOWBALL(X) \
    X(dict_snowball_Pg_magic_func) \
    X(dsnowball_init) X(pg_finfo_dsnowball_init) \
    X(dsnowball_lexize) X(pg_finfo_dsnowball_lexize)
PLPGSQL(FN)
SNOWBALL(FN)

struct sym {
    const char *name;
    void (*fn)(void);
};

struct lib {
    const char *name;
    const struct sym *syms;
};

static const struct sym plpgsql[] = {
    {"Pg_magic_func", plpgsql_Pg_magic_func},
    {"_PG_init", plpgsql__PG_init},
    {"plpgsql_call_handler", plpgsql_call_handler},
    {"pg_finfo_plpgsql_call_handler", pg_finfo_plpgsql_call_handler},
    {"plpgsql_inline_handler", plpgsql_inline_handler},
    {"pg_finfo_plpgsql_inline_handler", pg_finfo_plpgsql_inline_handler},
    {"plpgsql_validator", plpgsql_validator},
    {"pg_finfo_plpgsql_validator", pg_finfo_plpgsql_validator},
    {0, 0},
};

static const struct sym snowball[] = {
    {"Pg_magic_func", dict_snowball_Pg_magic_func},
    {"dsnowball_init", dsnowball_init},
    {"pg_finfo_dsnowball_init", pg_finfo_dsnowball_init},
    {"dsnowball_lexize", dsnowball_lexize},
    {"pg_finfo_dsnowball_lexize", pg_finfo_dsnowball_lexize},
    {0, 0},
};

static const struct lib libs[] = {
    {"plpgsql", plpgsql},
    {"dict_snowball", snowball},
};

static const struct lib *find(const char *path)
{
    const char *base = strrchr(path, '/');
    size_t len;

    base = base ? base + 1 : path;
    len = strlen(base);
    if (len > 3 && !strcmp(base + len - 3, ".so"))
        len -= 3;
    for (size_t i = 0; i < sizeof libs / sizeof libs[0]; i++)
        if (strlen(libs[i].name) == len && !strncmp(libs[i].name, base, len))
            return &libs[i];
    return 0;
}

void *bramble_dlopen(const char *file)
{
    return (void *)find(file);
}

void *bramble_dlsym(void *handle, const char *name)
{
    const struct lib *lib = handle;

    for (const struct sym *s = lib->syms; s->name; s++)
        if (!strcmp(s->name, name))
            return (void *)s->fn;
    return 0;
}

int bramble_stat(const char *path, struct stat *st)
{
    const struct lib *lib = find(path);

    if (!lib)
        return stat(path, st);
    memset(st, 0, sizeof *st);
    st->st_dev = 0xb7a;
    st->st_ino = (ino_t)(lib - libs) + 1;
    st->st_mode = S_IFREG | 0755;
    return 0;
}
