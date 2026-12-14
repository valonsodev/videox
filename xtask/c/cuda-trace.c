// Optional NVIDIA CUPTI activity collector for the headless probe.
#include <cupti.h>
#include <stdio.h>
#include <stdlib.h>
#include <inttypes.h>
#include <stdatomic.h>

static _Atomic uint64_t sizes[11], counts[11], times[11], dropped;
static void CUPTIAPI allocate(uint8_t **data, size_t *bytes, size_t *records) {
    *bytes = 1024 * 1024;
    *data = malloc(*bytes);
    *records = 0;
}
static void CUPTIAPI complete(CUcontext context, uint32_t stream, uint8_t *data, size_t bytes,
                              size_t valid) {
    CUpti_Activity *record = NULL;
    while (cuptiActivityGetNextRecord(data, valid, &record) == CUPTI_SUCCESS) {
        if (record->kind != CUPTI_ACTIVITY_KIND_MEMCPY)
            continue;
        CUpti_ActivityMemcpy7 *copy = (void *)record;
        int k = copy->copyKind;
        if (k > 10)
            k = 0;
        sizes[k] += copy->bytes;
        counts[k]++;
        times[k] += copy->end - copy->start;
    }
    size_t lost = 0;
    cuptiActivityGetNumDroppedRecords(context, stream, &lost);
    dropped += lost;
    free(data);
}
static void finish(void) {
    cuptiActivityFlushAll(CUPTI_ACTIVITY_FLAG_FLUSH_FORCED);
    const char *names[] = {"unknown",       "host-device", "device-host",  "host-array",
                           "array-host",    "array-array", "array-device", "device-array",
                           "device-device", "host-host",   "peer"};
    for (int i = 0; i <= 10; i++)
        if (counts[i])
            fprintf(stderr, "cupti,%s,%" PRIu64 ",%" PRIu64 ",%" PRIu64 "\n", names[i], counts[i],
                    sizes[i], times[i]);
    fprintf(stderr, "cupti,dropped,%" PRIu64 ",0,0\n", dropped);
}
int InitializeInjection(void) {
    if (cuptiActivityRegisterCallbacks(allocate, complete) != CUPTI_SUCCESS ||
        cuptiActivityEnable(CUPTI_ACTIVITY_KIND_MEMCPY) != CUPTI_SUCCESS)
        return 0;
    atexit(finish);
    return 1;
}
