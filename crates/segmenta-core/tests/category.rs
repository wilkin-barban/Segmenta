//! Classifier contract (Fase 5, ítem 1): priority is known class, then the
//! extension of the final name, then the Content-Type, then `other`.

use segmenta_core::category::{classify, Category};

#[test]
fn extensions_map_to_their_category() {
    let cases: &[(&str, Category)] = &[
        ("movie.mkv", Category::Video),
        ("clip.mp4", Category::Video),
        ("song.flac", Category::Audio),
        ("track.mp3", Category::Audio),
        ("photo.jpg", Category::Images),
        ("icon.png", Category::Images),
        ("paper.pdf", Category::Documents),
        ("notes.txt", Category::Documents),
        ("book.epub", Category::Documents),
        ("setup.exe", Category::Programs),
        ("package.deb", Category::Programs),
        ("disk.iso", Category::Programs),
        ("backup.zip", Category::Archives),
        ("data.tar.gz", Category::Archives),
        ("pack.7z", Category::Archives),
        ("mystery.xyz", Category::Other),
        ("noextension", Category::Other),
    ];
    for (name, expected) in cases {
        assert_eq!(classify(None, Some(name), None), *expected, "{name}");
    }
}

#[test]
fn extensions_are_case_insensitive() {
    assert_eq!(classify(None, Some("MOVIE.MKV"), None), Category::Video);
    assert_eq!(classify(None, Some("Photo.JPEG"), None), Category::Images);
}

#[test]
fn the_known_class_wins_over_the_extension() {
    // A YouTube audio task whose file happens to end in .mp4 stays audio.
    assert_eq!(
        classify(Some(Category::Audio), Some("song.mp4"), None),
        Category::Audio
    );
    // A gallery file is an image whatever its name says.
    assert_eq!(
        classify(Some(Category::Images), Some("page.html"), None),
        Category::Images
    );
}

#[test]
fn the_content_type_decides_when_the_name_does_not() {
    assert_eq!(
        classify(None, Some("download"), Some("video/mp4")),
        Category::Video
    );
    assert_eq!(
        classify(None, Some("download"), Some("audio/mpeg")),
        Category::Audio
    );
    assert_eq!(
        classify(None, Some("download"), Some("image/png")),
        Category::Images
    );
    assert_eq!(
        classify(None, Some("download"), Some("application/pdf")),
        Category::Documents
    );
    assert_eq!(
        classify(None, Some("file.unknownext"), Some("application/zip")),
        Category::Archives
    );
    // Parameters and case in the header do not matter.
    assert_eq!(
        classify(None, Some("download"), Some("Video/MP4; charset=binary")),
        Category::Video
    );
    assert_eq!(
        classify(None, Some("download"), Some("application/octet-stream")),
        Category::Other
    );
}

#[test]
fn the_extension_wins_over_the_content_type() {
    assert_eq!(
        classify(None, Some("movie.mkv"), Some("application/octet-stream")),
        Category::Video
    );
}

#[test]
fn categories_round_trip_through_their_stable_keys() {
    for category in Category::ALL {
        assert_eq!(Category::parse(category.as_str()), Some(category));
    }
    assert_eq!(Category::parse("bogus"), None);
    assert_eq!(Category::parse(""), None);
}

#[test]
fn media_kinds_map_to_the_known_class() {
    use segmenta_core::category::known_from_media_kind;
    assert_eq!(known_from_media_kind("video"), Some(Category::Video));
    assert_eq!(
        known_from_media_kind("youtube_video"),
        Some(Category::Video)
    );
    assert_eq!(known_from_media_kind("audio"), Some(Category::Audio));
    assert_eq!(
        known_from_media_kind("youtube_audio"),
        Some(Category::Audio)
    );
    assert_eq!(known_from_media_kind("playlist"), Some(Category::Video));
    assert_eq!(known_from_media_kind("gallery"), Some(Category::Images));
    assert_eq!(known_from_media_kind("torrent"), None);
    assert_eq!(known_from_media_kind("direct"), None);
}
