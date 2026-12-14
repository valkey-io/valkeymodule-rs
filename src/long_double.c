#include <string.h>

#ifdef USE_REDISMODULE_API
#define REDISMODULE_API extern
#include "redismodule.h"
#define API(name) RedisModule_##name
#else
#define VALKEYMODULE_API extern
#include "valkeymodule.h"
#define API(name) ValkeyModule_##name
#endif

/* Rust owns opaque, possibly unaligned storage. Only C interprets its bytes. */
static long double unpack(const void *bytes) {
    long double value;
    memcpy(&value, bytes, sizeof(value));
    return value;
}

#define REQUIRE(name) if (!API(name)) return "ERR " #name " API unavailable"

const char *Export_StringToLongDouble(const void *str, void *out, size_t size) {
    REQUIRE(StringToLongDouble);
    if (size != sizeof(long double)) return "ERR long double ABI mismatch";
    long double value;
    if (API(StringToLongDouble)(str, &value) != 0)
        return "ERR invalid long double";
    memcpy(out, &value, sizeof(value));
    return NULL;
}

const char *Export_CreateStringFromLongDouble(void *ctx, const void *bytes, int human, void **out) {
    REQUIRE(CreateStringFromLongDouble);
    *out = API(CreateStringFromLongDouble)(ctx, unpack(bytes), human);
    return *out ? NULL : "ERR CreateStringFromLongDouble failed";
}

const char *Export_ReplyWithLongDouble(void *ctx, const void *bytes) {
    REQUIRE(ReplyWithLongDouble);
    return API(ReplyWithLongDouble)(ctx, unpack(bytes)) == 0 ? NULL : "ERR ReplyWithLongDouble failed";
}

const char *Export_SaveLongDouble(void *io, const void *bytes) {
    REQUIRE(SaveLongDouble);
    REQUIRE(IsIOError);
    API(SaveLongDouble)(io, unpack(bytes));
    return API(IsIOError)(io) ? "ERR saving long double" : NULL;
}

const char *Export_LoadLongDouble(void *io, void *out, size_t size) {
    REQUIRE(LoadLongDouble);
    REQUIRE(IsIOError);
    if (size != sizeof(long double)) return "ERR long double ABI mismatch";
    long double value = API(LoadLongDouble)(io);
    if (API(IsIOError)(io)) return "ERR loading long double";
    memcpy(out, &value, sizeof(value));
    return NULL;
}
