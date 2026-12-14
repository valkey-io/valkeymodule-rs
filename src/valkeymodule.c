#include "valkeymodule.h"

// ValkeyModule_Init is defined as a static function and so won't be exported as
// a symbol. Export a version under a slightly different name so that we can
// get access to it from Rust.

int Export_ValkeyModule_Init(ValkeyModuleCtx *ctx, const char *name, int ver, int apiver) {
    return ValkeyModule_Init(ctx, name, ver, apiver);
}

void Export_ValkeyModule_InitAPI(ValkeyModuleCtx *ctx) {
    ValkeyModule_InitAPI(ctx);
}

// With use-redismodule-api, Valkey initialization is skipped. Resolve optional
// Valkey-only APIs through the server's GetApi function instead. Unsupported
// names leave their pointers NULL.
void Export_ValkeyModule_InitOptionalAPI(int (*get_api)(const char *, void *)) {
    if (get_api == NULL) return;
    get_api("ValkeyModule_IncrExternalMemory", (void *)&ValkeyModule_IncrExternalMemory);
    get_api("ValkeyModule_DecrExternalMemory", (void *)&ValkeyModule_DecrExternalMemory);
}
