#pragma once
#include <algorithm>
#include <array>
#include <cmath>
#include <complex>
#include <cstddef>
#include <vector>

namespace rc {

// Takes steady noise (fans, hum, hiss) and, when strong, lone key clicks out of a
// microphone. Works on 48 kHz stereo in place and delays the sound by 21 ms.
//
// Left and right go through one transform together, left as the real part and right as
// the imaginary one. The gain of each frequency is a plain number, the same for both,
// so the two sides never mix.
class NoiseFilter {
    static constexpr size_t N = 1024, HOP = 512, BINS = N / 2 + 1, PARTS = 8, PART_LEN = 18;
    using C = std::complex<float>;
    int level; // 1 light, 2 strong
    std::array<float, N> window{};
    std::array<C, N / 2> turn{};
    std::array<size_t, N> order{};
    std::vector<C> in = std::vector<C>(N), work = std::vector<C>(N), tail = std::vector<C>(HOP);
    std::vector<float> smooth = std::vector<float>(BINS), noise = std::vector<float>(BINS, 1e-9f),
        clean = std::vector<float>(BINS), gain = std::vector<float>(BINS, 1.0f), low = std::vector<float>(BINS, 1e9f);
    std::array<std::vector<float>, PARTS> lows;
    size_t fill = 0, frames = 0, part = 0;
    int voiced = 0; // frames since a voice was last heard
    float gate = 1.0f;
    std::vector<C> ready; // finished sound, HOP long
    size_t given = 0;

    void transform(std::vector<C>& x, bool back) const {
        for (size_t i = 0; i < N; ++i) if (order[i] > i) std::swap(x[i], x[order[i]]);
        for (size_t len = 2; len <= N; len *= 2) {
            const size_t half = len / 2, step = N / len;
            for (size_t at = 0; at < N; at += len) for (size_t k = 0; k < half; ++k) {
                const C w = back ? std::conj(turn[k * step]) : turn[k * step];
                const C a = x[at + k], b = x[at + k + half];
                const C m(b.real() * w.real() - b.imag() * w.imag(), b.real() * w.imag() + b.imag() * w.real());
                x[at + k] = a + m;
                x[at + k + half] = a - m;
            }
        }
    }

    void frame() {
        for (size_t i = 0; i < N; ++i) work[i] = in[i] * window[i];
        transform(work, false);
        const bool starting = frames < 12;
        const float floor = level == 2 ? 0.04f : 0.2f, over = level == 2 ? 3.0f : 1.8f;
        float log_sum = 0.0f, sum = 0.0f, loud = 0.0f;
        int counted = 0;
        for (size_t k = 0; k < BINS; ++k) {
            const C a = work[k], b = std::conj(work[(N - k) & (N - 1)]);
            const float p = 0.5f * (std::norm(a) + std::norm(b)) + 1e-12f;
            smooth[k] = frames ? 0.75f * smooth[k] + 0.25f * p : p;
            low[k] = std::min(low[k], smooth[k]);
            float least = low[k];
            for (const auto& l : lows) least = std::min(least, l[k]);
            // The quietest moment of the last second and a half is the noise, a little under its mean.
            const float guess = starting ? smooth[k] : least * 1.7f;
            noise[k] = frames ? 0.9f * noise[k] + 0.1f * guess : guess;
            const float now = p / (noise[k] * over);
            const float before = clean[k] / (noise[k] * over);
            const float likely = 0.94f * before + 0.06f * std::max(0.0f, now - 1.0f);
            float g = std::sqrt(likely / (1.0f + likely));
            g = std::clamp(g * (1.0f + 0.2f * std::min(1.0f, now)), floor, 1.0f);
            clean[k] = g * g * p;
            gain[k] = g;
            if (k >= 5 && k < 86) { // 230 Hz to 4 kHz, where a voice is
                log_sum += std::log(p); sum += p; loud += std::log1p(p / noise[k]); ++counted;
            }
        }
        if (++frames % PART_LEN == 0) {
            lows[part] = low;
            part = (part + 1) % PARTS;
            low.assign(BINS, 1e9f);
        }
        // A voice has clear tones; a key click is spread over every frequency.
        const float flat = std::exp(log_sum / counted) / (sum / counted);
        if (loud / counted > 1.3f && flat < 0.22f) voiced = 0; else ++voiced;
        const float want = level == 2 && voiced > 22 && !starting ? 0.12f : 1.0f;
        const float was = gate;
        gate += (want - gate) * (want > gate ? 1.0f : 0.25f);
        for (size_t k = 0; k < BINS; ++k) {
            // 75 Hz and under is rumble, never a voice.
            const float g = k < 2 ? floor * gain[k] : gain[k];
            work[k] *= g;
            if (k && k < N / 2) work[N - k] *= g;
        }
        transform(work, true);
        ready.resize(HOP);
        for (size_t i = 0; i < HOP; ++i) {
            const float fade = was + (gate - was) * float(i) / float(HOP);
            ready[i] = (tail[i] + work[i] * (window[i] / float(N))) * fade;
            tail[i] = work[i + HOP] * (window[i + HOP] / float(N));
        }
        given = 0;
        std::copy(in.begin() + HOP, in.end(), in.begin());
        fill = HOP;
    }

public:
    explicit NoiseFilter(int how) : level(how) {
        for (size_t i = 0; i < N; ++i) {
            window[i] = std::sin(3.14159265f * (float(i) + 0.5f) / float(N));
            size_t r = 0;
            for (size_t b = 0, v = i; b < 10; ++b, v >>= 1) r = (r << 1) | (v & 1);
            order[i] = r;
        }
        for (size_t i = 0; i < N / 2; ++i) turn[i] = std::polar(1.0f, -6.2831853f * float(i) / float(N));
        for (auto& l : lows) l.assign(BINS, 1e9f);
        ready.assign(HOP, C{});
        fill = HOP;
    }
    int strength() const { return level; }
    // How far the next sample handed out is behind the one put in.
    static constexpr size_t delay() { return N; }

    void run(float* stereo, size_t n) {
        for (size_t i = 0; i < n; ++i) {
            C& s = reinterpret_cast<C*>(stereo)[i];
            in[fill++] = s;
            s = given < ready.size() ? ready[given++] : C{};
            if (fill == N) frame();
        }
    }
};

} // namespace rc
