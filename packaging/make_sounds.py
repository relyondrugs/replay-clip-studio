"""Makes the clip sounds in assets/sounds from nothing but arithmetic, so they are free to
share. Run: python packaging/make_sounds.py   (needs numpy)"""
import wave
from pathlib import Path

import numpy as np

SR = 48000
OUT = Path(__file__).resolve().parent.parent / "assets/sounds"
noise = np.random.default_rng(7)


def t(secs):
    return np.arange(int(SR * secs)) / SR


def place(out, at, part):
    i = int(at * SR)
    out[i : i + len(part)] += part[: len(out) - i]


def band(x, low, high):
    f = np.fft.rfft(x)
    hz = np.fft.rfftfreq(len(x), 1 / SR)
    f *= 1 / (1 + (low / np.maximum(hz, 1)) ** 4) / (1 + (hz / high) ** 4)
    return np.fft.irfft(f, len(x))


def chime():
    """Two soft bell notes, going up."""
    out = np.zeros(int(SR * 0.6))
    for at, hz, loud in ((0, 1046.5, 0.8), (0.085, 1568.0, 1.0)):
        x = t(0.6 - at)
        note = sum(a * np.sin(2 * np.pi * hz * m * x) * np.exp(-x * d) for m, a, d in ((1, 1, 9), (2.0, 0.28, 16), (3.01, 0.12, 28)))
        place(out, at, loud * note * np.minimum(x / 0.003, 1))
    return out


def shutter():
    """A camera shutter: open, then close a little lower."""
    out = np.zeros(int(SR * 0.3))
    for at, low, high, loud, body in ((0, 1800, 9000, 1.0, 420), (0.085, 1100, 6000, 0.85, 300)):
        x = t(0.12)
        click = band(noise.standard_normal(len(x)), low, high) * np.exp(-x * 75)
        click /= abs(click).max()
        place(out, at, loud * (click + 0.45 * np.sin(2 * np.pi * body * x) * np.exp(-x * 60)))
    return out


def pop():
    """One round bubble pop."""
    x = t(0.2)
    hz = 380 + 620 * (1 - np.exp(-x * 38))
    return np.sin(2 * np.pi * np.cumsum(hz) / SR) * np.exp(-x * 26) * np.minimum(x / 0.002, 1)


def thump():
    """A low hit with a short tick on top, easy to feel under game sound."""
    x = t(0.4)
    hz = 95 + 170 * np.exp(-x * 40)
    low = np.tanh(2.2 * np.sin(2 * np.pi * np.cumsum(hz) / SR)) * np.exp(-x * 11)
    tick = band(noise.standard_normal(len(x)), 1500, 7000) * np.exp(-x * 160)
    return low + 0.5 * tick / abs(tick).max()


def save(name, x):
    x = x * np.minimum(1, (len(x) - np.arange(len(x))) / (0.02 * SR))
    # Same loudness for all: the loudest 50 ms, never above -3 dB at the top.
    n = int(0.05 * SR)
    rms = np.sqrt(np.convolve(band(x, 200, 12000) ** 2, np.ones(n) / n).max())
    x = x * min(0.22 / rms, 0.7 / abs(x).max())
    both = np.repeat((x * 32767).round().astype("<i2")[:, None], 2, 1)
    with wave.open(str(OUT / f"{name}.wav"), "wb") as f:
        f.setnchannels(2)
        f.setsampwidth(2)
        f.setframerate(SR)
        f.writeframes(both.tobytes())
    print(f"{name:8} {len(x) / SR:.2f} s  top {20 * np.log10(abs(x).max()):.1f} dB")


OUT.mkdir(parents=True, exist_ok=True)
for make in (chime, shutter, pop, thump):
    save(make.__name__, make())
