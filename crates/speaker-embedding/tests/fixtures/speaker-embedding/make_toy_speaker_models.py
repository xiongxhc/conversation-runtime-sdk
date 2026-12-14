"""Writes the three toy voice embedding models the tests load.

Invocation, from the repository root:

    python3 crates/speaker-embedding/tests/fixtures/speaker-embedding/make_toy_speaker_models.py crates/speaker-embedding/tests/fixtures/speaker-embedding

Needs Python with onnx and numpy. Last run with onnx 1.23.2 and numpy 2.5.5.

This script is not part of any gate. It is run by hand when a toy model has to be
rewritten; the tests read only the files it writes, and pin their digests.

No model holds trained weights. Each takes `feats`, float32 [B, T, 80], the
filterbank features with each bin's mean removed:

- toy-speaker.onnx: the mean over frames of the squared features, summed in 16
  groups of 5 bins. Output `embs`, [B, 16].
- toy-speaker-b.onnx: the same in 20 groups of 4 bins. Output `embs`, [B, 20].
- toy-no-vector.onnx: the features unchanged. Output `embs`, [B, T, 80].

No producer name, version or doc string is set, and each file is serialised
deterministically, so a second run writes the same bytes.
"""

import sys
from pathlib import Path

import numpy as np
from onnx import TensorProto, helper, numpy_helper

BINS = 80
OPSET = 13
IR_VERSION = 7


def feats():
    return helper.make_tensor_value_info("feats", TensorProto.FLOAT, ["B", "T", BINS])


def write(path, nodes, output_shape, initializers=()):
    graph = helper.make_graph(
        nodes,
        "toy",
        [feats()],
        [helper.make_tensor_value_info("embs", TensorProto.FLOAT, output_shape)],
        initializer=list(initializers),
    )
    model = helper.make_model(
        graph,
        opset_imports=[helper.make_opsetid("", OPSET)],
        ir_version=IR_VERSION,
    )
    path.write_bytes(model.SerializeToString(deterministic=True))


def grouping(groups, width):
    matrix = np.zeros((BINS, groups), dtype=np.float32)
    for j in range(BINS):
        matrix[j][j // width] = 1.0
    return numpy_helper.from_array(matrix, name="groups")


def toy_speaker(path, groups, width):
    nodes = [
        helper.make_node("Mul", ["feats", "feats"], ["squared"]),
        helper.make_node("ReduceMean", ["squared"], ["variance"], axes=[1], keepdims=0),
        helper.make_node("MatMul", ["variance", "groups"], ["embs"]),
    ]
    write(path, nodes, ["B", groups], [grouping(groups, width)])


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: make_toy_speaker_models.py <fixture directory>")
    directory = Path(sys.argv[1])
    toy_speaker(directory / "toy-speaker.onnx", 16, 5)
    toy_speaker(directory / "toy-speaker-b.onnx", 20, 4)
    write(
        directory / "toy-no-vector.onnx",
        [helper.make_node("Identity", ["feats"], ["embs"])],
        ["B", "T", BINS],
    )


if __name__ == "__main__":
    main()
