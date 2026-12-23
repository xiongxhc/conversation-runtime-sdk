"""Writes a publisher's reference vectors for one voice embedding model file.

Invocation, from the repository root:

    python3 crates/speaker-embedding/tests/fixtures/speaker-embedding/make_embedding_reference.py --kind <kind name> --model <model file> --out crates/speaker-embedding/tests/fixtures/speaker-embedding

Needs Python with numpy, torch, torchaudio and onnxruntime.

This script is not part of any gate. It is run by hand when a model file is
measured; the real-model test reads only the files it writes.

For each committed 2 s signal it computes the features exactly as
make_fbank_reference.py does for the kind, runs the model with onnxruntime on
input 0, and writes output 0 as little-endian float32 to
reference-<first 16 hex digits of the model's SHA-256>-<signal>.f32le. It prints
nothing but the names of the files it writes. The signals are generated from
noise and tones; no recording is involved.
"""

import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnxruntime
import torch
import torchaudio.compliance.kaldi as kaldi

SIGNALS = ("sweep", "gated")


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


PREPARATIONS = {"wespeaker-fbank-v1": wespeaker, "3dspeaker-fbank-v1": threed}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--kind", required=True, choices=sorted(PREPARATIONS))
    parser.add_argument("--model", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    arguments = parser.parse_args()

    prepare = PREPARATIONS[arguments.kind]
    model_bytes = arguments.model.read_bytes()
    digest16 = hashlib.sha256(model_bytes).hexdigest()[:16]
    session = onnxruntime.InferenceSession(model_bytes, providers=["CPUExecutionProvider"])
    input_name = session.get_inputs()[0].name

    for signal in SIGNALS:
        samples = (arguments.out / f"signal-{signal}.s16le").read_bytes()
        x = np.frombuffer(samples, dtype="<i2").astype(np.float32) / 32768.0
        x = torch.from_numpy(x.copy()).reshape(1, -1)
        f = prepare(x)
        f = f - f.mean(dim=0, keepdim=True)
        feats = f.numpy().astype(np.float32)[np.newaxis, :, :]
        output = session.run(None, {input_name: feats})[0]
        name = f"reference-{digest16}-{signal}.f32le"
        (arguments.out / name).write_bytes(np.asarray(output, dtype="<f4").reshape(-1).tobytes())
        print(name)


if __name__ == "__main__":
    main()
