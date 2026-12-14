"""Writes the generated signals and the publishers' filterbank references.

Invocation, from the repository root:

    python3 crates/speaker-embedding/tests/fixtures/speaker-embedding/make_fbank_reference.py crates/speaker-embedding/tests/fixtures/speaker-embedding

Needs Python with numpy, torch and torchaudio. Last run with numpy 2.5.5,
torch 2.15.0 and torchaudio 2.11.1.

This script is not part of any gate. It is run by hand when a fixture has to be
rewritten; the tests read only the files it writes.

Every signal is generated here from noise and tones; no recording is involved.
"""

import sys
from pathlib import Path

import numpy as np
import torch
import torchaudio.compliance.kaldi as kaldi

SAMPLE_RATE = 16000
SIGNAL_SAMPLES = 32000
REFERENCE_SAMPLES = 4000


def sweep_signal():
    t = np.arange(SIGNAL_SAMPLES) / SAMPLE_RATE
    duration = SIGNAL_SAMPLES / SAMPLE_RATE
    low, high = 200.0, 4000.0
    phase = 2.0 * np.pi * (low * t + (high - low) * t * t / (2.0 * duration))
    noise = np.random.default_rng(1).uniform(-0.02, 0.02, SIGNAL_SAMPLES)
    return 0.3 * np.sin(phase) + noise


def gated_signal():
    t = np.arange(SIGNAL_SAMPLES) / SAMPLE_RATE
    noise = np.random.default_rng(2).uniform(-0.02, 0.02, SIGNAL_SAMPLES)
    gate = (np.arange(SIGNAL_SAMPLES) // (SAMPLE_RATE // 10)) % 2 == 0
    return noise + np.where(gate, 0.3 * np.sin(2.0 * np.pi * 1000.0 * t), 0.0)


def to_s16le(signal):
    return np.round(signal * 32767).astype("<i2")


def wespeaker(x):
    return kaldi.fbank(
        x * (1 << 15),
        num_mel_bins=80,
        frame_length=25,
        frame_shift=10,
        dither=0.0,
        sample_frequency=16000,
        window_type="hamming",
        use_energy=False,
    )


def threed(x):
    return kaldi.fbank(x, num_mel_bins=80, sample_frequency=16000, dither=0)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: make_fbank_reference.py <fixture directory>")
    directory = Path(sys.argv[1])
    for name, signal in (("sweep", sweep_signal()), ("gated", gated_signal())):
        samples = to_s16le(signal)
        (directory / f"signal-{name}.s16le").write_bytes(samples.tobytes())
        read_back = np.frombuffer(samples.tobytes(), dtype="<i2").astype(np.float32) / 32768.0
        x = torch.from_numpy(read_back[:REFERENCE_SAMPLES].copy()).reshape(1, REFERENCE_SAMPLES)
        for preparation, call in (("wespeaker", wespeaker), ("3dspeaker", threed)):
            f = call(x)
            f = f - f.mean(dim=0, keepdim=True)
            assert tuple(f.shape) == (23, 80), tuple(f.shape)
            values = f.numpy().astype("<f4")
            (directory / f"fbank-{preparation}-{name}.f32le").write_bytes(values.tobytes())


if __name__ == "__main__":
    main()
