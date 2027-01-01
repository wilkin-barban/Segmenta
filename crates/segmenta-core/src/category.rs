//! File categories (Fase 5, ítem 1): a fixed set of stable keys and a pure
//! classifier that decides, at add time, which category a task belongs to.
//!
//! The classifier is deliberately pure — no settings, no filesystem — so the
//! daemon's destination resolution and every test share exactly one table.
//! Priority: (1) the class the task already knows (a YouTube audio task, a
//! gallery), (2) the extension of the final file name, (3) the `Content-Type`
//! when the add knows it, (4) [`Category::Other`].

/// One file category. The string form is the stable key stored in
/// `category_dirs`, in the task row and in the `category` add parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    /// Films, clips and video streams.
    Video,
    /// Music, podcasts and audio streams.
    Audio,
    /// Still images.
    Images,
    /// Readable documents and office files.
    Documents,
    /// Installers, packages and disk images.
    Programs,
    /// Compressed archives.
    Archives,
    /// Anything the table does not know.
    Other,
}

impl Category {
    /// Every category, in display order.
    pub const ALL: [Category; 7] = [
        Category::Video,
        Category::Audio,
        Category::Images,
        Category::Documents,
        Category::Programs,
        Category::Archives,
        Category::Other,
    ];

    /// The stable key (`video`, `audio`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Video => "video",
            Category::Audio => "audio",
            Category::Images => "images",
            Category::Documents => "documents",
            Category::Programs => "programs",
            Category::Archives => "archives",
            Category::Other => "other",
        }
    }

    /// Parse a stable key; anything else is not a category.
    pub fn parse(value: &str) -> Option<Category> {
        Category::ALL
            .into_iter()
            .find(|category| category.as_str() == value)
    }
}

/// Extensions classified as video.
const VIDEO_EXTENSIONS: &[&str] = &[
    "3gp", "asf", "avi", "flv", "m4v", "mkv", "mov", "mp4", "mpe", "mpeg", "mpg", "ogv", "qt",
    "rm", "rmvb", "webm", "wmv",
];

/// Extensions classified as audio.
const AUDIO_EXTENSIONS: &[&str] = &[
    "aac", "aif", "aiff", "flac", "m4a", "mp3", "mpa", "oga", "ogg", "opus", "ra", "wav", "wma",
];

/// Extensions classified as images.
const IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "bmp", "gif", "heic", "heif", "ico", "jpeg", "jpg", "jxl", "png", "svg", "tif", "tiff",
    "webp",
];

/// Extensions classified as documents.
const DOCUMENT_EXTENSIONS: &[&str] = &[
    "csv", "doc", "docx", "epub", "md", "mobi", "odt", "pdf", "pps", "ppt", "pptx", "rtf", "txt",
    "xls", "xlsx",
];

/// Extensions classified as programs (installers, packages, disk images).
const PROGRAM_EXTENSIONS: &[&str] = &[
    "apk", "appimage", "bin", "deb", "dmg", "exe", "img", "iso", "jar", "msi", "msix", "msu",
    "pkg", "rpm", "sea", "vsix", "whl", "xpi",
];

/// Extensions classified as archives.
const ARCHIVE_EXTENSIONS: &[&str] = &[
    "7z", "ace", "arj", "bz2", "cab", "gz", "gzip", "lzh", "lz4", "rar", "sit", "sitx", "tar",
    "tgz", "xz", "z", "zip", "zst",
];

/// Category of one lower-case extension without the dot, when the table knows it.
fn from_extension(extension: &str) -> Option<Category> {
    let table: &[(&[&str], Category)] = &[
        (VIDEO_EXTENSIONS, Category::Video),
        (AUDIO_EXTENSIONS, Category::Audio),
        (IMAGE_EXTENSIONS, Category::Images),
        (DOCUMENT_EXTENSIONS, Category::Documents),
        (PROGRAM_EXTENSIONS, Category::Programs),
        (ARCHIVE_EXTENSIONS, Category::Archives),
    ];
    table
        .iter()
        .find(|(extensions, _)| extensions.contains(&extension))
        .map(|(_, category)| *category)
}

/// Category of a `Content-Type` value, when it decides on its own. Parameters
/// (`; charset=...`) and case are ignored.
fn from_content_type(content_type: &str) -> Option<Category> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if let Some(kind) = mime.strip_prefix("video/") {
        let _ = kind;
        return Some(Category::Video);
    }
    if mime.starts_with("audio/") {
        return Some(Category::Audio);
    }
    if mime.starts_with("image/") {
        return Some(Category::Images);
    }
    if mime.starts_with("text/") {
        return Some(Category::Documents);
    }
    Some(match mime.as_str() {
        "application/pdf"
        | "application/epub+zip"
        | "application/rtf"
        | "application/msword"
        | "application/vnd.ms-excel"
        | "application/vnd.ms-powerpoint"
        | "application/vnd.oasis.opendocument.text"
        | "application/vnd.oasis.opendocument.spreadsheet"
        | "application/vnd.oasis.opendocument.presentation"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Category::Documents
        }
        "application/zip"
        | "application/x-7z-compressed"
        | "application/x-rar"
        | "application/vnd.rar"
        | "application/x-rar-compressed"
        | "application/x-tar"
        | "application/gzip"
        | "application/x-gzip"
        | "application/x-bzip2"
        | "application/x-xz"
        | "application/x-compress"
        | "application/x-archive"
        | "application/zstd" => Category::Archives,
        "application/vnd.microsoft.portable-executable"
        | "application/x-msdownload"
        | "application/x-msi"
        | "application/x-deb"
        | "application/x-debian-package"
        | "application/x-rpm"
        | "application/x-iso9660-image"
        | "application/x-apple-diskimage"
        | "application/vnd.android.package-archive" => Category::Programs,
        _ => return None,
    })
}

/// The known class of a media/gallery task kind, when it fixes the category:
/// video and YouTube kinds are video (audio kinds are audio), galleries are
/// images. Anything else (`direct`, `torrent`, ...) fixes nothing.
pub fn known_from_media_kind(media_kind: &str) -> Option<Category> {
    match media_kind {
        "video" | "youtube_video" | "playlist" | "youtube_playlist" | "stream" => {
            Some(Category::Video)
        }
        "audio" | "youtube_audio" => Some(Category::Audio),
        "gallery" => Some(Category::Images),
        _ => None,
    }
}

/// Classify one task. `known` is the class the add already knows (see
/// [`known_from_media_kind`]); `filename` is the final file name (only its
/// extension is read, case-insensitively); `content_type` is the type the add
/// knows, when it knows one.
pub fn classify(
    known: Option<Category>,
    filename: Option<&str>,
    content_type: Option<&str>,
) -> Category {
    if let Some(category) = known {
        return category;
    }
    if let Some(filename) = filename {
        if let Some(extension) = filename.rsplit('.').next().filter(|ext| {
            // `rsplit` yields the whole name when there is no dot: that is a
            // name, not an extension.
            filename.contains('.') && !ext.is_empty() && !ext.contains(['/', '\\'])
        }) {
            if let Some(category) = from_extension(&extension.to_ascii_lowercase()) {
                return category;
            }
        }
    }
    if let Some(content_type) = content_type {
        if let Some(category) = from_content_type(content_type) {
            return category;
        }
    }
    Category::Other
}
