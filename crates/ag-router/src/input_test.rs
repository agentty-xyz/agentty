//! Turn input image validation, size bounds, and data-URL serialization tests.

use crate::input::{ImageContent, ImageMediaType, InputBlock, InputError, TurnInput};

fn png_image(extra_bytes: usize) -> ImageContent {
    let mut bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.resize(bytes.len() + extra_bytes, 0x11);
    ImageContent::new(ImageMediaType::Png, bytes).expect("valid PNG signature")
}

#[test]
fn rejects_invalid_or_oversized_images() {
    // Arrange
    let invalid = vec![0, 1, 2, 3];
    let oversized = vec![0; ImageContent::MAX_BYTES + 1];

    // Act / Assert
    assert_eq!(
        ImageContent::new(ImageMediaType::Png, vec![]),
        Err(InputError::InvalidImage)
    );
    assert_eq!(
        ImageContent::new(ImageMediaType::Png, invalid),
        Err(InputError::InvalidImage)
    );
    assert_eq!(
        ImageContent::new(ImageMediaType::Png, oversized),
        Err(InputError::ImageTooLarge)
    );
}

#[test]
fn bounds_image_count_and_encoded_input_size() {
    // Arrange
    let image = InputBlock::Image(png_image(1));

    // Act / Assert
    assert_eq!(
        TurnInput::new(vec![image; TurnInput::MAX_IMAGES + 1]),
        Err(InputError::TooManyImages),
    );
    assert_eq!(
        TurnInput::new(vec![InputBlock::Text(
            "x".repeat(TurnInput::MAX_ENCODED_BYTES + 1)
        )]),
        Err(InputError::EncodedInputTooLarge),
    );
    let large_image = png_image(9 * 1024 * 1024);
    assert_eq!(
        TurnInput::new(vec![InputBlock::Image(large_image); 4]),
        Err(InputError::ImagesTooLarge),
    );
}

#[test]
fn serializes_validated_image_as_data_url() {
    // Arrange
    let image = ImageContent::new(
        ImageMediaType::Jpeg,
        vec![0xFF, 0xD8, 0xFF, 0xE0, 0x22, 0x22],
    )
    .expect("valid JPEG signature");

    // Act
    let data_url = image.to_data_url();

    // Assert
    assert_eq!(data_url, "data:image/jpeg;base64,/9j/4CIi");
    assert_eq!(
        format!("{image:?}"),
        "ImageContent { bytes: 6, media_type: Jpeg }"
    );
}

#[test]
fn shared_prefix_marks_only_a_proper_prefix() {
    // Arrange
    let blocks = vec![
        InputBlock::Text("shared".to_string()),
        InputBlock::Text("own".to_string()),
    ];
    let input = TurnInput::new(blocks).expect("valid input");

    // Act
    let unmarked = input.clone();
    let marked = input.clone().with_shared_prefix(1);
    let whole = input.with_shared_prefix(2);

    // Assert
    assert_eq!(unmarked.shared_prefix(), 0);
    assert_eq!(marked.shared_prefix(), 1);
    assert_eq!(whole.shared_prefix(), 0);
}

#[test]
fn split_text_joins_text_only_input_with_a_shared_prefix() {
    // Arrange
    let text = TurnInput::new(vec![
        InputBlock::Text("shared".to_string()),
        InputBlock::Text("own".to_string()),
    ])
    .expect("valid input");
    let with_image = TurnInput::new(vec![
        InputBlock::Text("shared".to_string()),
        InputBlock::Image(png_image(1)),
    ])
    .expect("valid input");

    // Act
    let unmarked = text.split_text();
    let joined = text.with_shared_prefix(1).split_text();
    let image_parts = with_image.with_shared_prefix(1).split_text();

    // Assert
    assert_eq!(unmarked, None);
    assert_eq!(joined.as_deref(), Some("shared\n\nown"));
    assert_eq!(image_parts, None);
}
