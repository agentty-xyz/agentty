//! A tiny BERT-shaped ONNX model and tokenizer, on disk with their checksums
//! in `sha256sum` format, for the suites that load the local model. The
//! model's "last hidden state" of a token is the token's row of its table,
//! 384 numbers wide as the released model's vectors are.

use std::path::Path;

use prost::Message;
use serde_json::json;
use sha2::{Digest, Sha256};
use tract_onnx::pb::tensor_proto::DataType;
use tract_onnx::pb::tensor_shape_proto::{Dimension, dimension};
use tract_onnx::pb::type_proto::{self, Value as TypeValue};
use tract_onnx::pb::{
    AttributeProto, GraphProto, ModelProto, NodeProto, OperatorSetIdProto, TensorProto,
    TensorShapeProto, TypeProto, ValueInfoProto, attribute_proto,
};

/// The width of the released model's vectors.
const WIDTH: usize = 384;

/// The fixture's vocabulary: `[UNK]` is 1, `[CLS]` 2, and `[SEP]` 3.
const VOCABULARY: [&str; 7] = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "plan", "search", "##es"];

/// The first four numbers of each token's row.
const ROWS: [[f32; 4]; 7] = [
    [0.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 5.0, 0.0],
    [0.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 3.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 4.0],
];

/// Returns the fixture's `tokenizer.json`.
fn tokenizer() -> Vec<u8> {
    let vocab: serde_json::Map<String, serde_json::Value> = VOCABULARY
        .iter()
        .enumerate()
        .map(|(id, token)| ((*token).to_owned(), json!(id)))
        .collect();

    json!({
        "version": "1.0",
        "normalizer": {
            "type": "BertNormalizer",
            "clean_text": true,
            "handle_chinese_chars": true,
            "strip_accents": null,
            "lowercase": true
        },
        "pre_tokenizer": { "type": "BertPreTokenizer" },
        "model": {
            "type": "WordPiece",
            "unk_token": "[UNK]",
            "continuing_subword_prefix": "##",
            "max_input_chars_per_word": 12,
            "vocab": vocab
        }
    })
    .to_string()
    .into_bytes()
}

/// Returns a tensor type of `element` with `dimensions`.
fn tensor_type(element: DataType, dimensions: &[dimension::Value]) -> TypeProto {
    TypeProto {
        value: Some(TypeValue::TensorType(type_proto::Tensor {
            elem_type: element as i32,
            shape: Some(TensorShapeProto {
                dim: dimensions
                    .iter()
                    .map(|value| Dimension {
                        value: Some(value.clone()),
                        ..Dimension::default()
                    })
                    .collect(),
            }),
        })),
        ..TypeProto::default()
    }
}

/// Returns a graph value named `name`.
fn value_info(name: &str, element: DataType, dimensions: &[dimension::Value]) -> ValueInfoProto {
    ValueInfoProto {
        name: name.to_owned(),
        r#type: Some(tensor_type(element, dimensions)),
        ..ValueInfoProto::default()
    }
}

/// Returns the ONNX model whose output gathers the rows of the table at the
/// ids of its first input.
fn model() -> Vec<u8> {
    let sequence = [
        dimension::Value::DimValue(1),
        dimension::Value::DimParam("sequence".to_owned()),
    ];
    let mut hidden = sequence.to_vec();
    hidden.push(dimension::Value::DimValue(
        i64::try_from(WIDTH).unwrap_or(i64::MAX),
    ));
    let table: Vec<f32> = ROWS
        .iter()
        .flat_map(|row| {
            let mut padded = row.to_vec();
            padded.resize(WIDTH, 0.0);

            padded
        })
        .collect();
    let gather = NodeProto {
        input: vec!["table".to_owned(), "input_ids".to_owned()],
        output: vec!["hidden".to_owned()],
        name: "gather".to_owned(),
        op_type: "Gather".to_owned(),
        attribute: vec![AttributeProto {
            name: "axis".to_owned(),
            r#type: attribute_proto::AttributeType::Int as i32,
            i: 0,
            ..AttributeProto::default()
        }],
        ..NodeProto::default()
    };
    let graph = GraphProto {
        node: vec![gather],
        name: "fixture".to_owned(),
        initializer: vec![TensorProto {
            dims: vec![7, i64::try_from(WIDTH).unwrap_or(i64::MAX)],
            data_type: DataType::Float as i32,
            float_data: table,
            name: "table".to_owned(),
            ..TensorProto::default()
        }],
        input: ["input_ids", "attention_mask"]
            .iter()
            .map(|name| value_info(name, DataType::Int64, &sequence))
            .collect(),
        output: vec![value_info("hidden", DataType::Float, &hidden)],
        ..GraphProto::default()
    };

    ModelProto {
        ir_version: 8,
        opset_import: vec![OperatorSetIdProto {
            domain: String::new(),
            version: 13,
        }],
        graph: Some(graph),
        ..ModelProto::default()
    }
    .encode_to_vec()
}

/// Returns the hexadecimal SHA-256 of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Writes the fixture's two files into `directory` where the provider looks
/// for them, and returns their checksums in `sha256sum` format.
pub(crate) fn write(directory: &Path) -> std::io::Result<String> {
    let (model, tokenizer) = (model(), tokenizer());
    std::fs::create_dir_all(directory.join("onnx"))?;
    std::fs::write(directory.join("onnx/model_int8.onnx"), &model)?;
    std::fs::write(directory.join("tokenizer.json"), &tokenizer)?;

    Ok(format!(
        "{}  onnx/model_int8.onnx\n{}  tokenizer.json\n",
        sha256(&model),
        sha256(&tokenizer)
    ))
}
