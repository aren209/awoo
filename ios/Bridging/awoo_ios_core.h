#ifndef AWOO_IOS_CORE_H
#define AWOO_IOS_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct AwooEngine AwooEngine;

typedef struct AwooPushResult {
    char *partial_text;
    float speech_prob;
    float silence_ms;
    bool heard_speech;
    bool eou_triggered;
} AwooPushResult;

typedef struct AwooFinishResult {
    char *text;
    char *detected_lang;
} AwooFinishResult;

AwooEngine *awoo_engine_create(const char *models_dir, uint32_t threads, char **error_out);
void awoo_engine_destroy(AwooEngine *engine);

int32_t awoo_engine_start(
    AwooEngine *engine,
    const char *lang_mode,
    const char *start_lang,
    uint32_t beam,
    bool strip_ellipsis,
    bool strip_period,
    const char *replacements_toml
);

AwooPushResult awoo_engine_push_audio(AwooEngine *engine, const float *samples, size_t count);
void awoo_push_result_free(AwooPushResult res);

AwooFinishResult awoo_engine_finish(AwooEngine *engine);
void awoo_finish_result_free(AwooFinishResult res);

void awoo_engine_cancel(AwooEngine *engine);

int32_t awoo_gunzip_file(const char *src_gz_path, const char *dst_path, char **error_out);
void awoo_string_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif /* AWOO_IOS_CORE_H */
