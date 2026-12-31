#include "sonalloy_dsp.h"

#include "Synthesis/oscillator.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <limits>
#include <new>
#include <stdexcept>

struct OscillatorConfig {
    float sample_rate = 0.0f;
    int32_t waveform = SONALLOY_DSP_WAVEFORM_SINE;
};

struct OscillatorState {
    daisysp::Oscillator oscillator;
    double triangle_phase = 0.0;
    double triangle_phase_inc = 0.0;
};

struct sonalloy_dsp_oscillator {
    OscillatorConfig config;
    OscillatorState state;
    bool prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    bool throw_on_process = false;
#endif
};

struct VariableOscillatorConfig {
    double sample_rate = 0.0;
};

struct VariableOscillatorState {
    double master_increment = 0.0;
    double slave_increment = 0.0;
    double master_phase = 0.0;
    double slave_phase = 0.0;
    double next_sample = 0.0;
    double previous_pw = 0.5;
    double waveshape = 0.0;
    double pulse_width = 0.5;
    bool high = false;
};

struct sonalloy_dsp_variable_oscillator {
    VariableOscillatorConfig config;
    VariableOscillatorState state;
    bool prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    bool throw_on_process = false;
#endif
};

constexpr int32_t kModalMaxModes = 24;
constexpr uint32_t kModalControlFrames = 16;
constexpr double kPi = 3.14159265358979323846;

struct ModalSvfState {
    double ic1eq = 0.0;
    double ic2eq = 0.0;
};

struct ModalMode {
    double frequency = 0.0;
    double damping = 1.0;
    double g = 0.0;
    double a1 = 0.0;
    double a2 = 0.0;
    double a3 = 0.0;
    double gain_left = 0.0;
    double gain_right = 0.0;
};

struct sonalloy_dsp_modal_resonator {
    double sample_rate = 0.0;
    int32_t mode_count = 0;
    ModalSvfState states[kModalMaxModes][2];
    ModalMode modes[kModalMaxModes];
    uint32_t control_phase = 0;
    bool prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    bool throw_on_process = false;
#endif
};

namespace {

constexpr const char* kBackendVersion =
    "DaisySP V1.0.0 (a0494a3adb67f549e18dfd71a35fa656f65b38b6)";

bool valid_sample_rate(double sample_rate) {
    return std::isfinite(sample_rate) && sample_rate > 0.0 &&
           sample_rate <= static_cast<double>(std::numeric_limits<float>::max());
}

bool valid_frequency(float frequency_hz, float sample_rate) {
    return std::isfinite(frequency_hz) && frequency_hz >= 0.0f &&
           frequency_hz <= sample_rate * 0.5f;
}

bool valid_variable_frequency(float frequency_hz, float sample_rate) {
    return std::isfinite(frequency_hz) && frequency_hz > 0.0f &&
           frequency_hz <= sample_rate * 0.5f;
}

bool valid_modal_mode_count(int32_t mode_count) {
    return mode_count == 4 || mode_count == 8 || mode_count == 12 ||
           mode_count == 16 || mode_count == 20 || mode_count == 24;
}

bool valid_modal_frequency(float frequency_hz, double sample_rate) {
    return std::isfinite(frequency_hz) && frequency_hz > 0.0f &&
           static_cast<double>(frequency_hz) <= sample_rate * 0.45;
}

bool valid_modal_parameter(float value) {
    return std::isfinite(value) && value >= 0.0f && value <= 1.0f;
}

bool valid_phase(float phase) {
    return std::isfinite(phase) && phase >= 0.0f && phase <= 1.0f;
}

bool valid_pulse_width(float pulse_width) {
    return std::isfinite(pulse_width) && pulse_width >= 0.0f && pulse_width <= 1.0f;
}

bool valid_buffer_input(const float* buffer, uint32_t frames) {
    for (uint32_t index = 0; index < frames; ++index) {
        if (!std::isfinite(buffer[index])) {
            return false;
        }
    }
    return true;
}

constexpr double kModalMinQ = 4.0;
constexpr double kModalMaxQ = 2000.0;
constexpr double kModalFrequencyCeiling = 0.45;
constexpr double kModalPositionFloor = 0.08;

double lerp(float start, float end, double progress) {
    return static_cast<double>(start) +
           (static_cast<double>(end) - static_cast<double>(start)) * progress;
}

void clear_modal_states(sonalloy_dsp_modal_resonator* handle) {
    for (auto& modes : handle->states) {
        for (auto& channel : modes) {
            channel.ic1eq = 0.0;
            channel.ic2eq = 0.0;
        }
    }
    handle->control_phase = 0;
}

void clear_modal_outputs(float* output_left, float* output_right, uint32_t frames) {
    if (output_left != nullptr) {
        for (uint32_t index = 0; index < frames; ++index) {
            output_left[index] = 0.0f;
        }
    }
    if (output_right != nullptr) {
        for (uint32_t index = 0; index < frames; ++index) {
            output_right[index] = 0.0f;
        }
    }
}

double modal_position_weight(int32_t mode, double position) {
    const double clamped = std::min(std::max(position, 0.01), 0.99);
    const double weight = std::sin(kPi * static_cast<double>(mode + 1) * clamped);
    return std::max(std::fabs(weight), kModalPositionFloor);
}

void build_modal_modes(
    ModalMode* modes,
    int32_t mode_count,
    double sample_rate,
    double frequency_hz,
    double structure,
    double brightness,
    double decay,
    double position,
    double stereo_width
) {
    const double inharmonicity = 0.25 * structure * structure;
    const double base_q = kModalMinQ + (1.0 - decay) * (kModalMaxQ - kModalMinQ);
    const double brightness_q = 0.35 + 0.65 * brightness;
    const double last_mode = mode_count > 1 ? static_cast<double>(mode_count - 1) : 1.0;
    for (int32_t mode = 0; mode < mode_count; ++mode) {
        const double order = static_cast<double>(mode) / last_mode;
        const double ratio =
            static_cast<double>(mode + 1) * std::sqrt(1.0 + inharmonicity * static_cast<double>(mode) * static_cast<double>(mode));
        const double mode_frequency = frequency_hz * ratio;
        const double q = std::min(std::max(base_q * std::pow(brightness_q, order), kModalMinQ), kModalMaxQ);
        ModalMode& current = modes[mode];
        current.frequency = mode_frequency;
        current.damping = 1.0 / q;
        current.g = std::tan(kPi * mode_frequency / sample_rate);
        const double a1 = 1.0 / (1.0 + current.g * (current.g + current.damping));
        current.a1 = a1;
        current.a2 = current.g * a1;
        current.a3 = current.g * current.a2;
        const double spread = std::min(0.35 + 0.65 * order, 1.0);
        const double pan = mode == 0
            ? 0.0
            : (mode % 2 == 1 ? -1.0 : 1.0) * stereo_width * spread;
        const double angle = 0.25 * kPi * (pan + 1.0);
        const double weight = modal_position_weight(mode, position);
        // The unity-peak band-pass responds to a single-sample excitation with `k` gain,
        // so normalize the mode impulse response back to unity amplitude.
        const double impulse_gain = 1.0 / current.damping;
        current.gain_left = impulse_gain * weight * std::cos(angle);
        current.gain_right = impulse_gain * weight * std::sin(angle);
    }
}

void render_modal_chunk(
    sonalloy_dsp_modal_resonator* handle,
    const float* input,
    float* output_left,
    float* output_right,
    uint32_t input_offset,
    uint32_t frames,
    uint32_t output_offset
) {
    const ModalMode* modes = handle->modes;
    const double normalization = 1.0 / std::sqrt(static_cast<double>(handle->mode_count));
    const double ceiling = handle->sample_rate * kModalFrequencyCeiling;
    for (uint32_t frame = 0; frame < frames; ++frame) {
        const double sample = static_cast<double>(input[input_offset + frame]);
        double left = 0.0;
        double right = 0.0;
        for (int32_t mode = 0; mode < handle->mode_count; ++mode) {
            const ModalMode& current = modes[mode];
            if (!(current.frequency > 0.0) || current.frequency > ceiling) {
                continue;
            }
            double filtered[2];
            for (int32_t channel = 0; channel < 2; ++channel) {
                ModalSvfState& state = handle->states[mode][channel];
                const double v3 = sample - state.ic2eq;
                const double v1 = current.a1 * state.ic1eq + current.a2 * v3;
                const double v2 = state.ic2eq + current.a2 * state.ic1eq + current.a3 * v3;
                state.ic1eq = 2.0 * v1 - state.ic1eq;
                state.ic2eq = 2.0 * v2 - state.ic2eq;
                filtered[channel] = current.damping * v1;
            }
            left += filtered[0] * current.gain_left;
            right += filtered[1] * current.gain_right;
        }
        output_left[output_offset + frame] = static_cast<float>(left * normalization);
        output_right[output_offset + frame] = static_cast<float>(right * normalization);
    }
}

}  // namespace

namespace {

bool variable_waveshape(int32_t waveform, float* waveshape) {
    switch (waveform) {
        case SONALLOY_DSP_WAVEFORM_SAW:
            *waveshape = 0.5f;
            return true;
        case SONALLOY_DSP_WAVEFORM_TRIANGLE:
            *waveshape = 0.0f;
            return true;
        case SONALLOY_DSP_WAVEFORM_SQUARE:
        case SONALLOY_DSP_WAVEFORM_PULSE:
            *waveshape = 1.0f;
            return true;
        default:
            return false;
    }
}

void clear_variable_output(float* output, uint32_t frames) {
    if (output != nullptr) {
        for (uint32_t index = 0; index < frames; ++index) {
            output[index] = 0.0f;
        }
    }
}

double this_blep_sample(double t) {
    return 0.5 * t * t;
}

double next_blep_sample(double t) {
    t = 1.0 - t;
    return -0.5 * t * t;
}

double next_integrated_blep_sample(double t) {
    const double first = 0.5 * t;
    const double second = first * first;
    const double fourth = second * second;
    return 0.1875 - first + 1.5 * second - fourth;
}

double this_integrated_blep_sample(double t) {
    return next_integrated_blep_sample(1.0 - t);
}

double naive_variable_sample(
    double phase,
    double pulse_width,
    double slope_up,
    double slope_down,
    double triangle_amount,
    double square_amount
) {
    double saw = phase;
    const double square = phase < pulse_width ? 0.0 : 1.0;
    const double triangle = phase < pulse_width
        ? phase * slope_up
        : 1.0 - (phase - pulse_width) * slope_down;
    saw += (square - saw) * square_amount;
    saw += (triangle - saw) * triangle_amount;
    return saw;
}

double clamp_variable_pulse_width(double pulse_width, double slave_increment) {
    const double margin = std::fmax(2.0 * slave_increment, 1e-6);
    return std::fmin(std::fmax(pulse_width, margin), 1.0 - margin);
}

/// PolyBLAMP residual for a slope discontinuity `dt` samples away from a corner.
double triangle_blamp(double dt, double distance) {
    const double remaining = 1.0 - distance;
    return -dt * remaining * remaining * remaining / 6.0;
}

float process_triangle_sample(sonalloy_dsp_oscillator* handle) {
    const double phase = handle->state.triangle_phase;
    const double increment = handle->state.triangle_phase_inc;
    double output = phase < 0.5 ? 4.0 * phase - 1.0 : 3.0 - 4.0 * phase;

    if (increment > 0.0) {
        if (phase < increment) {
            output += 8.0 * triangle_blamp(increment, phase / increment);
        } else if (phase > 1.0 - increment) {
            output -= 8.0 * triangle_blamp(
                increment,
                (1.0 - phase) / increment
            );
        }
        double shifted = phase + 0.5;
        if (shifted >= 1.0) {
            shifted -= 1.0;
        }
        if (shifted < increment) {
            output -= 8.0 * triangle_blamp(increment, shifted / increment);
        } else if (shifted > 1.0 - increment) {
            output += 8.0 * triangle_blamp(
                increment,
                (1.0 - shifted) / increment
            );
        }
    }

    handle->state.triangle_phase += increment;
    if (handle->state.triangle_phase >= 1.0) {
        handle->state.triangle_phase -= 1.0;
    }
    return static_cast<float>(output);
}

void set_oscillator_frequency(sonalloy_dsp_oscillator* handle, float frequency_hz) {
    if (handle->config.waveform == SONALLOY_DSP_WAVEFORM_TRIANGLE) {
        handle->state.triangle_phase_inc = static_cast<double>(frequency_hz) /
            static_cast<double>(handle->config.sample_rate);
    } else {
        handle->state.oscillator.SetFreq(frequency_hz);
    }
}

void set_variable_frequencies(
    sonalloy_dsp_variable_oscillator* handle,
    double master_frequency_hz,
    double slave_frequency_hz
) {
    handle->state.master_increment = std::fmin(
        std::fmax(master_frequency_hz / handle->config.sample_rate, 1e-9),
        0.25
    );
    handle->state.slave_increment = std::fmin(
        std::fmax(slave_frequency_hz / handle->config.sample_rate, 1e-9),
        0.25
    );
}

double process_variable_sample(sonalloy_dsp_variable_oscillator* handle) {
    double next_sample = handle->state.next_sample;
    bool reset = false;
    bool transition_during_reset = false;
    double reset_time = 0.0;

    double this_sample = next_sample;
    next_sample = 0.0;

    const double square_amount = std::fmax(handle->state.waveshape - 0.5, 0.0) * 2.0;
    const double triangle_amount = std::fmax(1.0 - handle->state.waveshape * 2.0, 0.0);
    const double slope_up = 1.0 / handle->state.pulse_width;
    const double slope_down = 1.0 / (1.0 - handle->state.pulse_width);

    handle->state.master_phase += handle->state.master_increment;
    if (handle->state.master_phase >= 1.0) {
        handle->state.master_phase -= 1.0;
        reset_time = handle->state.master_phase / handle->state.master_increment;
        double slave_phase_at_reset = handle->state.slave_phase +
            (1.0 - reset_time) * handle->state.slave_increment;
        reset = true;
        if (slave_phase_at_reset >= 1.0) {
            slave_phase_at_reset -= 1.0;
            transition_during_reset = true;
        }
        if (!handle->state.high && slave_phase_at_reset >= handle->state.pulse_width) {
            transition_during_reset = true;
        }
        const double value = naive_variable_sample(
            slave_phase_at_reset,
            handle->state.pulse_width,
            slope_up,
            slope_down,
            triangle_amount,
            square_amount
        );
        this_sample -= value * this_blep_sample(reset_time);
        next_sample -= value * next_blep_sample(reset_time);
    }

    handle->state.slave_phase += handle->state.slave_increment;
    while (transition_during_reset || !reset) {
        if (!handle->state.high) {
            if (handle->state.slave_phase < handle->state.pulse_width) {
                break;
            }
            const double denom = handle->state.previous_pw - handle->state.pulse_width +
                handle->state.slave_increment;
            const double transition = denom > 1e-12
                ? std::min(
                    std::max(
                        (handle->state.slave_phase - handle->state.pulse_width) / denom,
                        0.0
                    ),
                    1.0
                )
                : 0.0;
            const double triangle_step =
                (slope_up + slope_down) * handle->state.slave_increment * triangle_amount;
            this_sample += square_amount * this_blep_sample(transition);
            next_sample += square_amount * next_blep_sample(transition);
            this_sample -= triangle_step * this_integrated_blep_sample(transition);
            next_sample -= triangle_step * next_integrated_blep_sample(transition);
            handle->state.high = true;
        }
        if (handle->state.high) {
            if (handle->state.slave_phase < 1.0) {
                break;
            }
            handle->state.slave_phase -= 1.0;
            const double transition = handle->state.slave_phase / handle->state.slave_increment;
            const double triangle_step =
                (slope_up + slope_down) * handle->state.slave_increment * triangle_amount;
            this_sample -= (1.0 - triangle_amount) * this_blep_sample(transition);
            next_sample -= (1.0 - triangle_amount) * next_blep_sample(transition);
            this_sample += triangle_step * this_integrated_blep_sample(transition);
            next_sample += triangle_step * next_integrated_blep_sample(transition);
            handle->state.high = false;
        }
    }

    if (reset) {
        handle->state.slave_phase = reset_time * handle->state.slave_increment;
        handle->state.high = false;
    }

    next_sample += naive_variable_sample(
        handle->state.slave_phase,
        handle->state.pulse_width,
        slope_up,
        slope_down,
        triangle_amount,
        square_amount
    );
    handle->state.previous_pw = handle->state.pulse_width;
    handle->state.next_sample = next_sample;
    return 2.0 * this_sample - 1.0;
}

float process_oscillator_sample(sonalloy_dsp_oscillator* handle) {
    if (handle->config.waveform == SONALLOY_DSP_WAVEFORM_TRIANGLE) {
        return process_triangle_sample(handle);
    }
    return handle->state.oscillator.Process();
}

double ramp_position(uint32_t index, uint32_t frames) {
    return frames == 0u
        ? 0.0
        : static_cast<double>(index) / static_cast<double>(frames);
}

/// Log-ratio of a positive ramp, used to interpolate log-scaled parameters
/// geometrically. A log-scaled parameter moves linearly in normalized space,
/// which is geometric in its native units. The ratio is kept in double
/// precision so a span stays as close to its endpoints as the engine's
/// single-precision span values allow.
double geometric_ramp_log_ratio(double start, double end) {
    return std::log(end / start);
}

double geometric_ramp_value(double start, double log_ratio, double position) {
    return start * std::exp(log_ratio * position);
}

float frequency_ramp_value(
    float start,
    float end,
    bool geometric,
    double log_ratio,
    double position
) {
    if (geometric) {
        return static_cast<float>(geometric_ramp_value(start, log_ratio, position));
    }
    return start + (end - start) * static_cast<float>(position);
}

}  // namespace

extern "C" const char* sonalloy_dsp_backend_version(void) {
    return kBackendVersion;
}

extern "C" uint32_t sonalloy_dsp_capabilities(void) {
    return SONALLOY_DSP_CAPABILITY_SINE |
           SONALLOY_DSP_CAPABILITY_SAW |
           SONALLOY_DSP_CAPABILITY_TRIANGLE |
           SONALLOY_DSP_CAPABILITY_SQUARE |
           SONALLOY_DSP_CAPABILITY_PULSE;
}

extern "C" sonalloy_dsp_oscillator* sonalloy_dsp_oscillator_create(void) {
    try {
        return new sonalloy_dsp_oscillator();
    } catch (...) {
        return nullptr;
    }
}

extern "C" void sonalloy_dsp_oscillator_destroy(sonalloy_dsp_oscillator* handle) {
    try {
        delete handle;
    } catch (...) {
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_prepare(
    sonalloy_dsp_oscillator* handle,
    double sample_rate,
    int32_t waveform
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    handle->prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    handle->throw_on_process = false;
#endif
    if (!valid_sample_rate(sample_rate)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
        uint8_t native_waveform = daisysp::Oscillator::WAVE_SIN;
        switch (waveform) {
            case SONALLOY_DSP_WAVEFORM_SINE:
                native_waveform = daisysp::Oscillator::WAVE_SIN;
                break;
            case SONALLOY_DSP_WAVEFORM_SAW:
                native_waveform = daisysp::Oscillator::WAVE_POLYBLEP_SAW;
                break;
            case SONALLOY_DSP_WAVEFORM_TRIANGLE:
                native_waveform = daisysp::Oscillator::WAVE_POLYBLEP_TRI;
                break;
            case SONALLOY_DSP_WAVEFORM_SQUARE:
            case SONALLOY_DSP_WAVEFORM_PULSE:
                native_waveform = daisysp::Oscillator::WAVE_POLYBLEP_SQUARE;
                break;
            default:
                return SONALLOY_DSP_UNSUPPORTED_WAVEFORM;
        }
        handle->config.sample_rate = static_cast<float>(sample_rate);
        handle->state.oscillator.Init(handle->config.sample_rate);
        handle->state.oscillator.SetAmp(1.0f);
        handle->state.oscillator.SetWaveform(native_waveform);
        handle->config.waveform = waveform;
        handle->state.triangle_phase = 0.0;
        handle->state.triangle_phase_inc =
            100.0 / static_cast<double>(handle->config.sample_rate);
        handle->prepared = true;
        return SONALLOY_DSP_OK;
    } catch (...) {
        handle->prepared = false;
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_reset(sonalloy_dsp_oscillator* handle) {
    return sonalloy_dsp_oscillator_reset_phase(handle, 0.0f);
}

extern "C" int32_t sonalloy_dsp_oscillator_reset_phase(
    sonalloy_dsp_oscillator* handle,
    float phase
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (!handle->prepared) {
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_phase(phase)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
        handle->state.oscillator.Reset(phase);
        if (handle->config.waveform == SONALLOY_DSP_WAVEFORM_TRIANGLE) {
            handle->state.triangle_phase = static_cast<double>(phase);
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_copy_state(
    sonalloy_dsp_oscillator* destination,
    const sonalloy_dsp_oscillator* source
) {
    if (destination == nullptr || source == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (!destination->prepared || !source->prepared) {
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (destination->config.sample_rate != source->config.sample_rate ||
        destination->config.waveform != source->config.waveform) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
        destination->state = source->state;
        return SONALLOY_DSP_OK;
    } catch (...) {
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_process_with_pulse_width(
    sonalloy_dsp_oscillator* handle,
    float frequency_hz,
    float pulse_width,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_frequency(frequency_hz, handle->config.sample_rate) ||
        !valid_pulse_width(pulse_width)) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native process test exception");
        }
#endif
        set_oscillator_frequency(handle, frequency_hz);
        handle->state.oscillator.SetPw(pulse_width);
        for (uint32_t index = 0; index < frames; ++index) {
            output[index] = process_oscillator_sample(handle);
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_process(
    sonalloy_dsp_oscillator* handle,
    float frequency_hz,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_frequency(frequency_hz, handle->config.sample_rate)) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native process test exception");
        }
#endif
        set_oscillator_frequency(handle, frequency_hz);
        for (uint32_t index = 0; index < frames; ++index) {
            output[index] = process_oscillator_sample(handle);
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_process_ramp(
    sonalloy_dsp_oscillator* handle,
    float start_frequency_hz,
    float end_frequency_hz,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_frequency(start_frequency_hz, handle->config.sample_rate) ||
        !valid_frequency(end_frequency_hz, handle->config.sample_rate)) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native ramp process test exception");
        }
#endif
        const bool geometric = start_frequency_hz > 0.0f && end_frequency_hz > 0.0f;
        const double log_ratio = geometric
            ? geometric_ramp_log_ratio(start_frequency_hz, end_frequency_hz)
            : 0.0;
        for (uint32_t index = 0; index < frames; ++index) {
            const double position = ramp_position(index, frames);
            const float frequency_hz = frequency_ramp_value(
                start_frequency_hz,
                end_frequency_hz,
                geometric,
                log_ratio,
                position
            );
            set_oscillator_frequency(handle, frequency_hz);
            output[index] = process_oscillator_sample(handle);
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_oscillator_process_ramp_with_pulse_width(
    sonalloy_dsp_oscillator* handle,
    float start_frequency_hz,
    float end_frequency_hz,
    float start_pulse_width,
    float end_pulse_width,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_frequency(start_frequency_hz, handle->config.sample_rate) ||
        !valid_frequency(end_frequency_hz, handle->config.sample_rate) ||
        !valid_pulse_width(start_pulse_width) ||
        !valid_pulse_width(end_pulse_width)) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native ramp process test exception");
        }
#endif
        const bool geometric = start_frequency_hz > 0.0f && end_frequency_hz > 0.0f;
        const double log_ratio = geometric
            ? geometric_ramp_log_ratio(start_frequency_hz, end_frequency_hz)
            : 0.0;
        for (uint32_t index = 0; index < frames; ++index) {
            const double position = ramp_position(index, frames);
            const float pulse_width = start_pulse_width +
                (end_pulse_width - start_pulse_width) * static_cast<float>(position);
            const float frequency_hz = frequency_ramp_value(
                start_frequency_hz,
                end_frequency_hz,
                geometric,
                log_ratio,
                position
            );
            set_oscillator_frequency(handle, frequency_hz);
            handle->state.oscillator.SetPw(pulse_width);
            output[index] = process_oscillator_sample(handle);
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        if (output != nullptr) {
            for (uint32_t index = 0; index < frames; ++index) {
                output[index] = 0.0f;
            }
        }
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" sonalloy_dsp_variable_oscillator*
sonalloy_dsp_variable_oscillator_create(void) {
    try {
        return new sonalloy_dsp_variable_oscillator();
    } catch (...) {
        return nullptr;
    }
}

extern "C" void sonalloy_dsp_variable_oscillator_destroy(
    sonalloy_dsp_variable_oscillator* handle
) {
    try {
        delete handle;
    } catch (...) {
    }
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_prepare(
    sonalloy_dsp_variable_oscillator* handle,
    double sample_rate,
    int32_t waveform
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    handle->prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    handle->throw_on_process = false;
#endif
    if (!valid_sample_rate(sample_rate)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    float waveshape = 0.0f;
    if (!variable_waveshape(waveform, &waveshape)) {
        return SONALLOY_DSP_UNSUPPORTED_WAVEFORM;
    }
    try {
        handle->config.sample_rate = sample_rate;
        handle->state.waveshape = static_cast<double>(waveshape);
        handle->state.pulse_width = 0.5;
        handle->state.previous_pw = 0.5;
        set_variable_frequencies(handle, 440.0, 220.0);
        handle->prepared = true;
        sonalloy_dsp_variable_oscillator_reset_phase(handle, 0.0f);
        return SONALLOY_DSP_OK;
    } catch (...) {
        handle->prepared = false;
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_reset(
    sonalloy_dsp_variable_oscillator* handle
) {
    return sonalloy_dsp_variable_oscillator_reset_phase(handle, 0.0f);
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_reset_phase(
    sonalloy_dsp_variable_oscillator* handle,
    float phase
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (!handle->prepared) {
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_phase(phase)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
        handle->state.master_phase = static_cast<double>(phase);
        handle->state.slave_phase = static_cast<double>(phase);
        handle->state.previous_pw = handle->state.pulse_width;
        handle->state.high = handle->state.slave_phase >= handle->state.pulse_width;
        const double square_amount = std::fmax(handle->state.waveshape - 0.5, 0.0) * 2.0;
        const double triangle_amount = std::fmax(1.0 - handle->state.waveshape * 2.0, 0.0);
        const double slope_up = 1.0 / handle->state.pulse_width;
        const double slope_down = 1.0 / (1.0 - handle->state.pulse_width);
        handle->state.next_sample = naive_variable_sample(
            handle->state.slave_phase,
            handle->state.pulse_width,
            slope_up,
            slope_down,
            triangle_amount,
            square_amount
        );
        return SONALLOY_DSP_OK;
    } catch (...) {
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_copy_state(
    sonalloy_dsp_variable_oscillator* destination,
    const sonalloy_dsp_variable_oscillator* source
) {
    if (destination == nullptr || source == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (!destination->prepared || !source->prepared) {
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (destination->config.sample_rate != source->config.sample_rate) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
        destination->state = source->state;
        return SONALLOY_DSP_OK;
    } catch (...) {
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_process(
    sonalloy_dsp_variable_oscillator* handle,
    float master_frequency_hz,
    float slave_frequency_hz,
    float pulse_width,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_variable_frequency(master_frequency_hz, handle->config.sample_rate) ||
        !valid_variable_frequency(slave_frequency_hz, handle->config.sample_rate) ||
        !valid_pulse_width(pulse_width)) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native variable oscillator test exception");
        }
#endif
        set_variable_frequencies(handle, master_frequency_hz, slave_frequency_hz);
        handle->state.pulse_width = clamp_variable_pulse_width(
            static_cast<double>(pulse_width),
            handle->state.slave_increment
        );
        for (uint32_t index = 0; index < frames; ++index) {
            output[index] = static_cast<float>(process_variable_sample(handle));
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_variable_oscillator_process_ramp(
    sonalloy_dsp_variable_oscillator* handle,
    float start_master_frequency_hz,
    float end_master_frequency_hz,
    float start_slave_frequency_hz,
    float end_slave_frequency_hz,
    float start_pulse_width,
    float end_pulse_width,
    float* output,
    uint32_t frames
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u && output == nullptr) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_variable_frequency(start_master_frequency_hz, handle->config.sample_rate) ||
        !valid_variable_frequency(end_master_frequency_hz, handle->config.sample_rate) ||
        !valid_variable_frequency(start_slave_frequency_hz, handle->config.sample_rate) ||
        !valid_variable_frequency(end_slave_frequency_hz, handle->config.sample_rate) ||
        !valid_pulse_width(start_pulse_width) ||
        !valid_pulse_width(end_pulse_width)) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native variable oscillator ramp test exception");
        }
#endif
        const double master_log_ratio = geometric_ramp_log_ratio(
            start_master_frequency_hz,
            end_master_frequency_hz
        );
        const double slave_log_ratio = geometric_ramp_log_ratio(
            start_slave_frequency_hz,
            end_slave_frequency_hz
        );
        for (uint32_t index = 0; index < frames; ++index) {
            const double position = ramp_position(index, frames);
            const double pulse_width = static_cast<double>(start_pulse_width) +
                (static_cast<double>(end_pulse_width) -
                 static_cast<double>(start_pulse_width)) * position;
            set_variable_frequencies(
                handle,
                geometric_ramp_value(start_master_frequency_hz, master_log_ratio, position),
                geometric_ramp_value(start_slave_frequency_hz, slave_log_ratio, position)
            );
            handle->state.pulse_width = clamp_variable_pulse_width(
                pulse_width,
                handle->state.slave_increment
            );
            output[index] = static_cast<float>(process_variable_sample(handle));
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        clear_variable_output(output, frames);
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" sonalloy_dsp_modal_resonator*
sonalloy_dsp_modal_resonator_create(void) {
    try {
        return new sonalloy_dsp_modal_resonator();
    } catch (...) {
        return nullptr;
    }
}

extern "C" void sonalloy_dsp_modal_resonator_destroy(
    sonalloy_dsp_modal_resonator* handle
) {
    try {
        delete handle;
    } catch (...) {
    }
}

extern "C" int32_t sonalloy_dsp_modal_resonator_prepare(
    sonalloy_dsp_modal_resonator* handle,
    double sample_rate,
    int32_t mode_count
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    handle->prepared = false;
#ifdef SONALLOY_DSP_TEST_HOOKS
    handle->throw_on_process = false;
#endif
    if (!valid_sample_rate(sample_rate) ||
        !valid_modal_mode_count(mode_count)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    try {
        handle->sample_rate = sample_rate;
        handle->mode_count = mode_count;
        clear_modal_states(handle);
        handle->prepared = true;
        return SONALLOY_DSP_OK;
    } catch (...) {
        handle->prepared = false;
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_modal_resonator_reset(
    sonalloy_dsp_modal_resonator* handle
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (!handle->prepared) {
        return SONALLOY_DSP_NOT_PREPARED;
    }
    try {
        clear_modal_states(handle);
        return SONALLOY_DSP_OK;
    } catch (...) {
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

extern "C" int32_t sonalloy_dsp_modal_resonator_process_ramp(
    sonalloy_dsp_modal_resonator* handle,
    const float* input,
    float* output_left,
    float* output_right,
    uint32_t frames,
    float start_frequency_hz,
    float end_frequency_hz,
    float start_structure,
    float end_structure,
    float start_brightness,
    float end_brightness,
    float start_decay,
    float end_decay,
    float start_position,
    float end_position,
    float start_stereo_width,
    float end_stereo_width
) {
    if (handle == nullptr) {
        return SONALLOY_DSP_NULL_HANDLE;
    }
    if (frames > 0u &&
        (input == nullptr || output_left == nullptr || output_right == nullptr)) {
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }
    if (!handle->prepared) {
        clear_modal_outputs(output_left, output_right, frames);
        return SONALLOY_DSP_NOT_PREPARED;
    }
    if (!valid_modal_frequency(start_frequency_hz, handle->sample_rate) ||
        !valid_modal_frequency(end_frequency_hz, handle->sample_rate) ||
        !valid_modal_parameter(start_structure) ||
        !valid_modal_parameter(end_structure) ||
        !valid_modal_parameter(start_brightness) ||
        !valid_modal_parameter(end_brightness) ||
        !valid_modal_parameter(start_decay) ||
        !valid_modal_parameter(end_decay) ||
        !valid_modal_parameter(start_position) ||
        !valid_modal_parameter(end_position) ||
        !valid_modal_parameter(start_stereo_width) ||
        !valid_modal_parameter(end_stereo_width) ||
        !valid_buffer_input(input, frames)) {
        clear_modal_outputs(output_left, output_right, frames);
        return SONALLOY_DSP_INVALID_ARGUMENT;
    }

    try {
#ifdef SONALLOY_DSP_TEST_HOOKS
        if (handle->throw_on_process) {
            handle->throw_on_process = false;
            throw std::runtime_error("native modal process test exception");
        }
#endif
        if (frames == 0u) {
            return SONALLOY_DSP_OK;
        }
        const auto update_modes = [&](uint32_t offset) {
            const double linear_progress = static_cast<double>(offset) /
                                           static_cast<double>(frames);
            const double frequency_progress = frames > 1u
                ? static_cast<double>(offset) / static_cast<double>(frames - 1u)
                : 0.0;
            const double frame_frequency = static_cast<double>(start_frequency_hz) *
                std::pow(static_cast<double>(end_frequency_hz) /
                             static_cast<double>(start_frequency_hz),
                         frequency_progress);
            build_modal_modes(
                handle->modes,
                handle->mode_count,
                handle->sample_rate,
                frame_frequency,
                lerp(start_structure, end_structure, linear_progress),
                lerp(start_brightness, end_brightness, linear_progress),
                lerp(start_decay, end_decay, linear_progress),
                lerp(start_position, end_position, linear_progress),
                lerp(start_stereo_width, end_stereo_width, linear_progress));
        };
        if (handle->control_phase == 0) {
            update_modes(0u);
        }
        uint32_t offset = 0;
        while (offset < frames) {
            if (offset > 0u && handle->control_phase == 0) {
                update_modes(offset);
            }
            const uint32_t chunk = std::min(kModalControlFrames - handle->control_phase,
                                            frames - offset);
            render_modal_chunk(handle, input, output_left, output_right, offset, chunk, offset);
            offset += chunk;
            handle->control_phase = (handle->control_phase + chunk) % kModalControlFrames;
        }
        for (uint32_t index = 0; index < frames; ++index) {
            if (!std::isfinite(output_left[index]) || !std::isfinite(output_right[index])) {
                clear_modal_outputs(output_left, output_right, frames);
                return SONALLOY_DSP_NON_FINITE;
            }
        }
        return SONALLOY_DSP_OK;
    } catch (...) {
        clear_modal_outputs(output_left, output_right, frames);
        return SONALLOY_DSP_NATIVE_EXCEPTION;
    }
}

#ifdef SONALLOY_DSP_TEST_HOOKS
extern "C" void sonalloy_dsp_test_arm_process_exception(
    sonalloy_dsp_oscillator* handle
) {
    if (handle != nullptr) {
        handle->throw_on_process = true;
    }
}

extern "C" void sonalloy_dsp_test_arm_variable_process_exception(
    sonalloy_dsp_variable_oscillator* handle
) {
    if (handle != nullptr) {
        handle->throw_on_process = true;
    }
}

extern "C" void sonalloy_dsp_test_arm_modal_process_exception(
    sonalloy_dsp_modal_resonator* handle
) {
    if (handle != nullptr) {
        handle->throw_on_process = true;
    }
}
#endif
