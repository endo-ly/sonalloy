#ifndef SONALLOY_STRETCH_H
#define SONALLOY_STRETCH_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct sonalloy_stretch sonalloy_stretch;

enum sonalloy_stretch_result {
    SONALLOY_STRETCH_OK = 0,
    SONALLOY_STRETCH_INVALID_ARGUMENT = 1,
    SONALLOY_STRETCH_NULL_HANDLE = 2,
    SONALLOY_STRETCH_NOT_PREPARED = 3,
    SONALLOY_STRETCH_NATIVE_EXCEPTION = 5,
    SONALLOY_STRETCH_NON_FINITE = 6
};

typedef enum sonalloy_stretch_preset {
    SONALLOY_STRETCH_PRESET_DEFAULT = 0,
    SONALLOY_STRETCH_PRESET_PERCUSSIVE = 1,
    SONALLOY_STRETCH_PRESET_PAD = 2
} sonalloy_stretch_preset_t;

const char* sonalloy_stretch_backend_version(void);

sonalloy_stretch* sonalloy_stretch_create(void);
void sonalloy_stretch_destroy(sonalloy_stretch* handle);
int32_t sonalloy_stretch_prepare(
    sonalloy_stretch* handle,
    int32_t channels,
    double sample_rate,
    sonalloy_stretch_preset_t preset,
    uint32_t max_input_frames,
    uint32_t max_output_frames
);
int32_t sonalloy_stretch_reset(sonalloy_stretch* handle);
int32_t sonalloy_stretch_set_transpose_factor(
    sonalloy_stretch* handle,
    float multiplier,
    float tonality_limit_hz
);
int32_t sonalloy_stretch_set_formant_semitones(
    sonalloy_stretch* handle,
    float semitones,
    bool compensate_pitch
);
int32_t sonalloy_stretch_set_formant_base(sonalloy_stretch* handle, float base_freq_hz);
int32_t sonalloy_stretch_output_seek_length(
    const sonalloy_stretch* handle,
    float playback_rate
);
int32_t sonalloy_stretch_output_seek(
    sonalloy_stretch* handle,
    const float* const* input_channels,
    uint32_t input_frames
);
int32_t sonalloy_stretch_process(
    sonalloy_stretch* handle,
    const float* const* input_buffers,
    uint32_t input_frames,
    float* const* output_buffers,
    uint32_t output_frames
);
int32_t sonalloy_stretch_flush(
    sonalloy_stretch* handle,
    float* const* output_buffers,
    uint32_t output_frames,
    float playback_rate
);
int32_t sonalloy_stretch_input_latency(const sonalloy_stretch* handle);
int32_t sonalloy_stretch_output_latency(const sonalloy_stretch* handle);
int32_t sonalloy_stretch_interval_samples(const sonalloy_stretch* handle);

#ifdef SONALLOY_DSP_TEST_HOOKS
void sonalloy_dsp_test_arm_stretch_process_exception(sonalloy_stretch* handle);
#endif

#ifdef __cplusplus
}
#endif

#endif
