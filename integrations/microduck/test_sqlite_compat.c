#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <sqlite3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int scalar(sqlite3 *db, const char *sql, int expected) {
    sqlite3_stmt *statement = NULL;
    int ok = sqlite3_prepare_v2(db, sql, -1, &statement, NULL) == SQLITE_OK &&
             sqlite3_step(statement) == SQLITE_ROW &&
             sqlite3_column_int(statement, 0) == expected;
    sqlite3_finalize(statement);
    return ok;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s expected-libsqlite3-path\n", argv[0]);
        return 2;
    }

    char actual_path[PATH_MAX], expected_path[PATH_MAX];
    Dl_info info;
    void *version_symbol = dlsym(RTLD_DEFAULT, "sqlite3_libversion");
    int actual_known = version_symbol && dladdr(version_symbol, &info) && realpath(info.dli_fname, actual_path);
    int expected_known = realpath(argv[1], expected_path) != NULL;
    int path_ok = actual_known && expected_known && strcmp(actual_path, expected_path) == 0;
    printf("loaded_library=%s\n", actual_known ? actual_path : "unavailable");
    printf("version=%s\nsource_id=%s\n", sqlite3_libversion(), sqlite3_sourceid());
    for (int i = 0;; ++i) {
        const char *option = sqlite3_compileoption_get(i);
        if (!option) break;
        printf("compile_option=%s\n", option);
    }

    int version_ok = strcmp(sqlite3_libversion(), SQLITE_VERSION) == 0;
    int source_ok = strcmp(sqlite3_sourceid(), SQLITE_SOURCE_ID) == 0;
    int fts_option = sqlite3_compileoption_used("ENABLE_FTS5");
    int unlock_option = sqlite3_compileoption_used("ENABLE_UNLOCK_NOTIFY");
    sqlite3 *db = NULL, *copy = NULL;
    int opened = sqlite3_open(":memory:", &db) == SQLITE_OK;
    int fts = opened && sqlite3_exec(db, "CREATE VIRTUAL TABLE docs USING fts5(content);"
                                        "INSERT INTO docs VALUES('microduck');", NULL, NULL, NULL) == SQLITE_OK &&
              scalar(db, "SELECT count(*) FROM docs WHERE docs MATCH 'microduck'", 1);
    int json = opened && scalar(db, "SELECT json_extract('{\"x\":7}', '$.x')", 7);

    void *symbol = dlsym(RTLD_DEFAULT, "sqlite3_unlock_notify");
    int (*unlock)(sqlite3 *, void (*)(void **, int), void *) = NULL;
    if (sizeof(unlock) == sizeof(symbol)) memcpy(&unlock, &symbol, sizeof(unlock));
    int unlock_call = opened && unlock && unlock(db, NULL, NULL) == SQLITE_OK;

    sqlite3_int64 size = 0;
    unsigned char *data = fts ? sqlite3_serialize(db, "main", &size, 0) : NULL;
    int serialized = 0;
    if (data && sqlite3_open(":memory:", &copy) == SQLITE_OK) {
        serialized = sqlite3_deserialize(copy, "main", data, size, size, SQLITE_DESERIALIZE_FREEONCLOSE) == SQLITE_OK;
        data = NULL;
    }
    int restored = serialized && scalar(copy, "SELECT count(*) FROM docs WHERE docs MATCH 'microduck'", 1);
    sqlite3_free(data);
    if (copy) sqlite3_close(copy);
    if (db) sqlite3_close(db);

    printf("version_match=%d\nsource_id_match=%d\nfts5_option=%d\nfts5_query=%d\njson_query=%d\n"
           "serialize_roundtrip=%d\nunlock_notify_option=%d\nunlock_notify_call=%d\n",
           version_ok, source_ok, fts_option, fts, json, restored, unlock_option, unlock_call);
    return path_ok && version_ok && source_ok && fts_option && fts && json && restored && unlock_option && unlock_call ? 0 : 1;
}
