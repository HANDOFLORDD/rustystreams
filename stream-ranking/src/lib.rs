use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RankingMode {
    #[default]
    Smart,
    Quality,
    Smallest,
    Seeders,
    Original,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebridAvailability {
    Cached,
    Uncached,
    Unknown,
    ProviderUnavailable,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RankInput {
    pub id: String,
    pub name: String,
    pub description: String,
    pub addon: String,
    pub original_index: usize,
    pub size_bytes: Option<u64>,
    pub seeders: Option<u32>,
    pub debrid: Option<DebridAvailability>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReasonKind {
    Positive,
    Negative,
    Neutral,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScoreReason {
    pub kind: ReasonKind,
    pub label: String,
    pub points: i32,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ParsedStream {
    pub quality_height: Option<u16>,
    pub source: Option<String>,
    pub codec: Option<String>,
    pub hdr: bool,
    pub dolby_vision: bool,
    pub audio: Option<String>,
    pub languages: Vec<String>,
    pub release_group: Option<String>,
    pub suspicious: bool,
    #[serde(default)]
    pub cached_debrid: bool,
    #[serde(default)]
    pub uncached_debrid: bool,
    #[serde(default)]
    pub debrid_tag: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StreamCardDisplay {
    pub quality_badge: String,
    pub hdr_badge: String,
    pub cache_badge: String,
    pub is_cached: bool,
    pub title_line: String,
    pub meta_line: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RankedStream {
    pub input: RankInput,
    pub parsed: ParsedStream,
    pub score: i32,
    pub reasons: Vec<ScoreReason>,
    pub filtered: bool,
}

pub fn rank_streams(
    inputs: impl IntoIterator<Item = RankInput>,
    mode: RankingMode,
    show_filtered: bool,
) -> Vec<RankedStream> {
    let mut streams = inputs
        .into_iter()
        .map(rank_one)
        .filter(|stream| show_filtered || mode == RankingMode::Original || !stream.filtered)
        .collect::<Vec<_>>();

    match mode {
        RankingMode::Original => streams.sort_by_key(|stream| stream.input.original_index),
        RankingMode::Quality => streams.sort_by(|left, right| {
            quality_sort_key(right)
                .cmp(&quality_sort_key(left))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Smallest => streams.sort_by(|left, right| {
            let left_size = effective_size_bytes(&left.input);
            let right_size = effective_size_bytes(&right.input);
            left_size
                .is_none()
                .cmp(&right_size.is_none())
                .then_with(|| left_size.unwrap_or(u64::MAX).cmp(&right_size.unwrap_or(u64::MAX)))
                .then_with(|| is_effectively_cached(right).cmp(&is_effectively_cached(left)))
                .then_with(|| compare_quality(right, left))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Seeders => streams.sort_by(|left, right| {
            let left_seeds = effective_seeders(&left.input);
            let right_seeds = effective_seeders(&right.input);
            left_seeds
                .is_none()
                .cmp(&right_seeds.is_none())
                .then_with(|| right_seeds.unwrap_or(0).cmp(&left_seeds.unwrap_or(0)))
                .then_with(|| is_effectively_cached(right).cmp(&is_effectively_cached(left)))
                .then_with(|| compare_quality(right, left))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Smart => streams.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| is_effectively_cached(right).cmp(&is_effectively_cached(left)))
                .then_with(|| quality_sort_key(right).cmp(&quality_sort_key(left)))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
    }
    streams
}

fn effective_size_bytes(input: &RankInput) -> Option<u64> {
    input
        .size_bytes
        .or_else(|| parse_size_bytes_from_text(&input.description))
        .or_else(|| parse_size_bytes_from_text(&input.name))
}

fn effective_seeders(input: &RankInput) -> Option<u32> {
    input
        .seeders
        .or_else(|| parse_seeders_from_text(&input.description))
        .or_else(|| parse_seeders_from_text(&input.name))
}

fn is_effectively_cached(stream: &RankedStream) -> bool {
    stream.input.debrid == Some(DebridAvailability::Cached) || stream.parsed.cached_debrid
}

fn source_rank(source: Option<&str>) -> u8 {
    match source {
        Some("REMUX") => 6,
        Some("BluRay") => 5,
        Some("WEB-DL") => 4,
        Some("WEBRip") => 3,
        Some("HDTV") => 2,
        Some("DVDRip") => 1,
        None => 1,
        Some("CAM" | "TS") => 0,
        _ => 1,
    }
}

fn hdr_rank(parsed: &ParsedStream) -> u8 {
    match (parsed.dolby_vision, parsed.hdr) {
        (true, true) => 3,
        (true, false) => 2,
        (false, true) => 1,
        (false, false) => 0,
    }
}

fn audio_rank(audio: Option<&str>) -> u8 {
    match audio {
        Some(a) if a.contains("Atmos") || a.contains("TrueHD") => 4,
        Some(a) if a.contains("DTS-HD") || a.contains("DTS:X") => 3,
        Some(a) if a.contains("DTS") || a.contains("DD+") || a.contains("EAC3") => 2,
        Some(_) => 1,
        None => 0,
    }
}

/// Strict lexicographic tuple for `RankingMode::Quality`:
/// Resolution > Source tier > HDR/DV > Cached Debrid > Audio > Size > Seeders.
fn quality_sort_key(stream: &RankedStream) -> (u16, u8, u8, bool, u8, u64, u32) {
    (
        stream.parsed.quality_height.unwrap_or(0),
        source_rank(stream.parsed.source.as_deref()),
        hdr_rank(&stream.parsed),
        is_effectively_cached(stream),
        audio_rank(stream.parsed.audio.as_deref()),
        effective_size_bytes(&stream.input).unwrap_or(0),
        effective_seeders(&stream.input).unwrap_or(0),
    )
}

fn compare_quality(left: &RankedStream, right: &RankedStream) -> Ordering {
    left.parsed
        .quality_height
        .unwrap_or(0)
        .cmp(&right.parsed.quality_height.unwrap_or(0))
}

fn rank_one(input: RankInput) -> RankedStream {
    let parsed = parse_stream(&input);
    let mut score = 0;
    let mut reasons = Vec::new();
    let mut reason = |kind, label: String, points| {
        score += points;
        reasons.push(ScoreReason {
            kind,
            label,
            points,
        });
    };

    if let Some(height) = parsed.quality_height {
        let points = match height {
            2160.. => 55,
            1440..=2159 => 44,
            1080..=1439 => 38,
            720..=1079 => 22,
            480..=719 => 10,
            _ => 2,
        };
        let label = if height >= 2160 {
            "4K video".to_owned()
        } else {
            format!("{height}p video")
        };
        reason(ReasonKind::Positive, label, points);
    }

    if let Some(source) = parsed.source.as_deref() {
        let points = match source {
            "REMUX" => 16,
            "BluRay" => 15,
            "WEB-DL" => 12,
            "WEBRip" => 8,
            "HDTV" => 4,
            "DVDRip" => 1,
            "CAM" | "TS" => -45,
            _ => 0,
        };
        if points != 0 {
            reason(
                if points > 0 {
                    ReasonKind::Positive
                } else {
                    ReasonKind::Negative
                },
                format!("{source} source"),
                points,
            );
        }
    }

    if let Some(codec) = parsed.codec.as_deref() {
        let points = match codec {
            "AV1" => 8,
            "HEVC" => 6,
            "H.264" => 3,
            _ => 0,
        };
        if points != 0 {
            reason(ReasonKind::Positive, format!("{codec} codec"), points);
        }
    }

    if parsed.dolby_vision && parsed.hdr {
        reason(ReasonKind::Positive, "Dolby Vision + HDR".to_owned(), 10);
    } else if parsed.dolby_vision {
        reason(ReasonKind::Positive, "Dolby Vision".to_owned(), 9);
    } else if parsed.hdr {
        reason(ReasonKind::Positive, "HDR".to_owned(), 7);
    }

    if let Some(audio) = parsed.audio.as_deref() {
        let points = if audio.contains("Atmos") || audio.contains("TrueHD") {
            7
        } else if audio.contains("DTS-HD") || audio.contains("DTS:X") {
            6
        } else if audio.contains("DTS") || audio.contains("DD+") {
            4
        } else {
            2
        };
        reason(ReasonKind::Positive, format!("{audio} audio"), points);
    }

    let cached_debrid =
        input.debrid == Some(DebridAvailability::Cached) || parsed.cached_debrid;
    let uncached_debrid = !cached_debrid
        && (input.debrid == Some(DebridAvailability::Uncached) || parsed.uncached_debrid);

    if cached_debrid {
        let label = match parsed.debrid_tag.as_deref() {
            Some(tag) => format!("Instant ({tag})"),
            None => "Instant on debrid".to_owned(),
        };
        reason(ReasonKind::Positive, label, 30);
    } else if uncached_debrid {
        reason(ReasonKind::Negative, "Uncached on debrid".to_owned(), -6);
    }

    let seeders = effective_seeders(&input);
    if let Some(seeders) = seeders {
        let points = if cached_debrid {
            // Cached Debrid streams play over CDN regardless of swarm size;
            // never penalize 0 seeders on cached streams.
            match seeders {
                100.. => 4,
                20..=99 => 2,
                _ => 0,
            }
        } else {
            match seeders {
                500.. => 15,
                100..=499 => 12,
                25..=99 => 8,
                5..=24 => 4,
                1..=4 => 0,
                0 => -18,
            }
        };
        if points != 0 {
            reason(
                if points > 0 {
                    ReasonKind::Positive
                } else {
                    ReasonKind::Negative
                },
                format!("{seeders} seeders"),
                points,
            );
        }
    }

    let size = effective_size_bytes(&input);
    if let Some(size) = size {
        let gib = size as f64 / 1_073_741_824.0;
        let points = if gib <= 0.12 {
            -10
        } else if gib <= 25.0 {
            4
        } else if gib >= 90.0 {
            -4
        } else {
            0
        };
        if points != 0 {
            reason(
                if points > 0 {
                    ReasonKind::Positive
                } else {
                    ReasonKind::Negative
                },
                format!("{gib:.1} GB"),
                points,
            );
        }
    }

    if parsed.suspicious {
        reason(
            ReasonKind::Negative,
            "Potential fake, password, or scam result".to_owned(),
            -1_000,
        );
    }

    RankedStream {
        input,
        parsed: parsed.clone(),
        score,
        reasons,
        filtered: parsed.suspicious,
    }
}

/// Normalize Cyrillic lookalikes in technical tokens (`4к` -> `4K`, `2160р` -> `2160P`,
/// `ГБ` -> `GB`, `МБ` -> `MB`) and uppercase ASCII so token matching works across
/// multilingual Torrentio/Comet/MediaFusion releases.
fn normalize_tech_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch {
            'к' | 'К' => 'K',
            'р' | 'Р' => 'P',
            'а' | 'А' => 'A',
            'е' | 'Е' => 'E',
            'о' | 'О' => 'O',
            'с' | 'С' => 'C',
            'т' | 'Т' => 'T',
            'х' | 'Х' => 'X',
            'в' | 'В' => 'B',
            'м' | 'М' => 'M',
            'н' | 'Н' => 'H',
            'г' | 'Г' => 'G',
            'б' | 'Б' => 'B',
            other => other.to_ascii_uppercase(),
        };
        out.push(mapped);
    }
    out
}

fn is_token_sep(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '.'
            | '_'
            | '-'
            | '/'
            | '\\'
            | '|'
            | '['
            | ']'
            | '('
            | ')'
            | '{'
            | '}'
            | ':'
            | ';'
            | ','
            | '•'
            | '·'
            | '~'
            | '!'
            | '?'
            | '"'
            | '\''
            | '«'
            | '»'
            | '⚡'
            | '⏳'
            | '☁'
            | '👤'
            | '👥'
            | '🌱'
            | '💾'
            | '⚙'
            | '≡'
            | '🗓'
            | '📺'
            | '🌐'
            | '🔊'
            | '🎬'
            | '\u{fe0f}'
    )
}

fn tokenize_normalized(text: &str) -> Vec<String> {
    text.split(is_token_sep)
        .filter(|tok| !tok.is_empty())
        .map(normalize_tech_token)
        .collect()
}

fn detect_debrid_from_text(name: &str, description: &str) -> (bool, bool, Option<String>) {
    let combined = format!("{name}\n{description}");
    let upper = combined.to_ascii_uppercase();

    // Explicit cached instant tags like [RD+], [AD+], [PM+], [TB+], [DL+], [ED+], [OC+], [PK+]
    for (needle, tag) in [
        ("[RD+]", "RD+"),
        ("[AD+]", "AD+"),
        ("[PM+]", "PM+"),
        ("[TB+]", "TB+"),
        ("[DL+]", "DL+"),
        ("[ED+]", "ED+"),
        ("[OC+]", "OC+"),
        ("[PK+]", "PK+"),
        ("RD+", "RD+"),
        ("AD+", "AD+"),
        ("PM+", "PM+"),
        ("TB+", "TB+"),
        ("ED+", "ED+"),
    ] {
        if upper.contains(needle) {
            return (true, false, Some(tag.to_owned()));
        }
    }

    // Explicit uncached / download tags like [RD download], [AD download], ⏳, ☁️
    for (needle, tag) in [
        ("[RD DOWNLOAD", "RD DL"),
        ("[AD DOWNLOAD", "AD DL"),
        ("[PM DOWNLOAD", "PM DL"),
        ("[TB DOWNLOAD", "TB DL"),
        ("[ED DOWNLOAD", "ED DL"),
        ("[DL DOWNLOAD", "DL"),
        ("UNCACHED", "Uncached"),
        ("NOT CACHED", "Uncached"),
    ] {
        if upper.contains(needle) {
            return (false, true, Some(tag.to_owned()));
        }
    }

    if combined.contains('⚡') {
        let tag = ["RD", "AD", "PM", "TB", "ED", "OC"]
            .into_iter()
            .find(|p| upper.contains(&format!("[{p}")))
            .map(|p| format!("{p}+"))
            .unwrap_or_else(|| "Instant".to_owned());
        return (true, false, Some(tag));
    }

    if combined.contains('⏳') || combined.contains('☁') {
        let tag = ["RD", "AD", "PM", "TB", "ED", "OC"]
            .into_iter()
            .find(|p| upper.contains(&format!("[{p}")))
            .map(|p| format!("{p} DL"))
            .unwrap_or_else(|| "Uncached".to_owned());
        return (false, true, Some(tag));
    }

    let tokens = tokenize_normalized(&combined);
    if tokens.iter().any(|t| t == "CACHED" || t == "INSTANT") {
        return (true, false, Some("Cached".to_owned()));
    }

    (false, false, None)
}

pub fn parse_stream(input: &RankInput) -> ParsedStream {
    let combined = format!("{} {}", input.name, input.description);
    let upper = combined.to_ascii_uppercase();
    let tokens = tokenize_normalized(&combined);
    let has_tok = |needle: &str| tokens.iter().any(|t| t == needle);
    let has_pair = |a: &str, b: &str| tokens.windows(2).any(|w| w[0] == a && w[1] == b);

    // Strict token-bounded resolution parsing — prevents false matches like
    // `48kHz` / `448kbps` -> `8K` or `384kbps` / `64kbps` -> `4K`.
    // Explicit pixel heights (`1080p`, `720p`, `480p`, etc.) MUST take
    // precedence over source descriptors like `"UHD BluRay 1080p"` (a 1080p
    // encode sourced from a UHD disc).
    let quality_height = if has_tok("4320P")
        || has_tok("4320I")
        || has_tok("8K")
        || has_tok("7680X4320")
    {
        Some(4320)
    } else if has_tok("2160P")
        || has_tok("2160I")
        || has_tok("4K")
        || has_tok("3840X2160")
        || has_tok("4096X2160")
    {
        Some(2160)
    } else if has_tok("1440P") || has_tok("2K") || has_tok("QHD") || has_tok("2560X1440") {
        Some(1440)
    } else if has_tok("1080P") || has_tok("1080I") || has_tok("FHD") || has_tok("1920X1080") {
        Some(1080)
    } else if has_tok("720P") || has_tok("720I") || has_tok("HD720") || has_tok("1280X720") {
        Some(720)
    } else if has_tok("576P") || has_tok("576I") {
        Some(576)
    } else if has_tok("540P") {
        Some(540)
    } else if has_tok("480P") || has_tok("480I") || has_tok("SD") {
        Some(480)
    } else if has_tok("360P") {
        Some(360)
    } else if has_tok("UHD") || has_tok("ULTRAHD") || has_pair("ULTRA", "HD") {
        Some(2160)
    } else {
        None
    };

    let source = if has_tok("REMUX") || has_tok("BDREMUX") {
        Some("REMUX".to_owned())
    } else if has_tok("BLURAY")
        || has_pair("BLU", "RAY")
        || has_tok("BDRIP")
        || has_tok("BRRIP")
        || has_tok("UHD-BLURAY")
    {
        Some("BluRay".to_owned())
    } else if has_tok("WEBDL") || has_pair("WEB", "DL") {
        Some("WEB-DL".to_owned())
    } else if has_tok("WEBRIP") || has_pair("WEB", "RIP") {
        Some("WEBRip".to_owned())
    } else if has_tok("HDTV") || has_tok("PDTV") || has_tok("SATRIP") {
        Some("HDTV".to_owned())
    } else if has_tok("DVDRIP") || has_tok("DVD") {
        Some("DVDRip".to_owned())
    } else if has_tok("CAM")
        || has_tok("CAMRIP")
        || has_tok("HDCAM")
        || has_tok("TELESYNC")
        || has_tok("HDTS")
        || has_tok("TELECINE")
        || has_tok("SCREENER")
        || has_tok("DVDSCR")
    {
        if has_tok("TELESYNC") || has_tok("HDTS") {
            Some("TS".to_owned())
        } else {
            Some("CAM".to_owned())
        }
    } else {
        None
    };

    let codec = if has_tok("AV1") || has_tok("AV01") {
        Some("AV1".to_owned())
    } else if has_tok("HEVC")
        || has_tok("H265")
        || has_tok("X265")
        || has_pair("H", "265")
    {
        Some("HEVC".to_owned())
    } else if has_tok("H264")
        || has_tok("X264")
        || has_tok("AVC")
        || has_pair("H", "264")
    {
        Some("H.264".to_owned())
    } else {
        None
    };

    let dolby_vision = has_tok("DV")
        || has_tok("DOVI")
        || has_tok("DOLBYVISION")
        || has_pair("DOLBY", "VISION");
    let hdr = has_tok("HDR")
        || has_tok("HDR10")
        || has_tok("HDR10+")
        || has_tok("HDR10PLUS")
        || has_tok("HLG")
        || upper.contains("HDR10+");

    let audio = if (has_tok("TRUEHD") && has_tok("ATMOS")) || upper.contains("TRUEHD ATMOS") {
        Some("TrueHD Atmos".to_owned())
    } else if has_tok("ATMOS") {
        Some("Atmos".to_owned())
    } else if has_tok("TRUEHD") {
        Some("TrueHD".to_owned())
    } else if has_tok("DTSHD") || has_pair("DTS", "HD") || has_pair("DTS", "X") || has_tok("DTSX")
    {
        Some("DTS-HD".to_owned())
    } else if has_tok("DTS") {
        Some("DTS".to_owned())
    } else if has_tok("EAC3")
        || has_tok("DDP")
        || has_tok("DDP5")
        || has_tok("DD+")
        || upper.contains("DD+")
        || upper.contains("DDP5.1")
        || upper.contains("EAC-3")
    {
        Some("DD+".to_owned())
    } else if has_tok("AC3") || has_tok("DD5") || upper.contains("DD5.1") {
        Some("AC3".to_owned())
    } else if has_tok("OPUS") {
        Some("Opus".to_owned())
    } else if has_tok("AAC") {
        Some("AAC".to_owned())
    } else {
        None
    };

    let languages = [
        ("ENGLISH", "English"),
        ("HINDI", "Hindi"),
        ("PORTUGUESE", "Portuguese"),
        ("ARABIC", "Arabic"),
        ("SPANISH", "Spanish"),
        ("FRENCH", "French"),
        ("JAPANESE", "Japanese"),
        ("MULTI", "Multi"),
    ]
    .into_iter()
    .filter(|(marker, _)| has_tok(marker))
    .map(|(_, language)| language.to_owned())
    .collect();

    let release_group = combined
        .split_whitespace()
        .rev()
        .find_map(|token| token.strip_prefix('-'))
        .filter(|group| !group.is_empty() && group.len() <= 24)
        .map(ToOwned::to_owned);

    let suspicious = [
        "PASSW0RD",
        "CLICK HERE",
        "FREE BITCOIN",
        "INSTALL CODEC",
        "EXE INCLUDED",
        "PASSWORD.TXT",
    ]
    .iter()
    .any(|marker| upper.contains(marker))
        || (has_tok("PASSWORD")
            && (has_tok("ZIP")
                || has_tok("RAR")
                || has_tok("ARCHIVE")
                || has_tok("UNLOCK")
                || has_tok("PROTECTED")))
        || (has_tok("FAKE") && (has_tok("CODEC") || has_tok("INSTALL") || has_tok("EXE")));

    let (cached_debrid, uncached_debrid, debrid_tag) =
        detect_debrid_from_text(&input.name, &input.description);

    ParsedStream {
        quality_height,
        source,
        codec,
        hdr,
        dolby_vision,
        audio,
        languages,
        release_group,
        suspicious,
        cached_debrid,
        uncached_debrid,
        debrid_tag,
    }
}

/// Build clean, structured card fields for the Details stream drawer so rows
/// never clip or crowd raw multiline torrent descriptions.
pub fn build_stream_card_display(
    name: &str,
    raw_description: &str,
    provider: &str,
    parsed: &ParsedStream,
    size_bytes: Option<u64>,
    seeders: Option<u32>,
    debrid: Option<DebridAvailability>,
) -> StreamCardDisplay {
    let quality_badge = match parsed.quality_height {
        Some(4320..) => "8K".to_owned(),
        Some(2160..=4319) => "4K".to_owned(),
        Some(1440..=2159) => "1440p".to_owned(),
        Some(1080..=1439) => "1080p".to_owned(),
        Some(720..=1079) => "720p".to_owned(),
        Some(576..=719) => "576p".to_owned(),
        Some(540..=575) => "540p".to_owned(),
        Some(480..=539) => "480p".to_owned(),
        Some(h) => format!("{h}p"),
        None => "HD".to_owned(),
    };

    let hdr_badge = match (parsed.dolby_vision, parsed.hdr) {
        (true, true) => "DV · HDR".to_owned(),
        (true, false) => "DV".to_owned(),
        (false, true) => "HDR".to_owned(),
        (false, false) => String::new(),
    };

    let is_cached = debrid == Some(DebridAvailability::Cached) || parsed.cached_debrid;
    let cache_badge = if let Some(tag) = parsed.debrid_tag.as_ref() {
        tag.clone()
    } else if is_cached {
        "Instant".to_owned()
    } else if debrid == Some(DebridAvailability::Uncached) || parsed.uncached_debrid {
        "Uncached".to_owned()
    } else {
        short_provider_label(provider, name)
    };

    // Pick the cleanest primary title line (skipping pure emoji/stats lines).
    let raw_lines: Vec<&str> = raw_description
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let title_line = raw_lines
        .iter()
        .copied()
        .find(|line| !is_meta_only_line(line))
        .or_else(|| raw_lines.first().copied())
        .map(|s| s.replace('\t', " "))
        .unwrap_or_else(|| name.replace('\n', " ").trim().to_owned());

    // Extract tracker/indexer source suffix after `≡` or `⚙️` if present.
    let indexer = extract_indexer_from_text(raw_description);

    // Assemble a clean, crisp 1-line metadata summary.
    let mut meta_parts: Vec<String> = Vec::with_capacity(6);
    if let Some(sz) = size_bytes {
        meta_parts.push(format_size(sz));
    }
    if let Some(s) = seeders {
        meta_parts.push(format!("{s} seeds"));
    }
    if let Some(src) = parsed.source.as_deref() {
        meta_parts.push(src.to_owned());
    }
    if let Some(codec) = parsed.codec.as_deref() {
        meta_parts.push(codec.to_owned());
    }
    if let Some(audio) = parsed.audio.as_deref() {
        meta_parts.push(audio.to_owned());
    }
    if let Some(idx) = indexer {
        meta_parts.push(idx);
    } else if !provider.trim().is_empty() && !provider.eq_ignore_ascii_case(&cache_badge) {
        meta_parts.push(short_provider_label(provider, ""));
    }

    StreamCardDisplay {
        quality_badge,
        hdr_badge,
        cache_badge,
        is_cached,
        title_line,
        meta_line: meta_parts.join(" · "),
    }
}

fn is_meta_only_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('👤')
        || trimmed.starts_with('👥')
        || trimmed.starts_with('💾')
        || trimmed.starts_with('⚙')
        || trimmed.starts_with('≡')
        || trimmed.starts_with('🗓')
        || trimmed.starts_with('📺')
        || trimmed.starts_with('⚡')
        || trimmed.starts_with('🌐')
        || (trimmed.contains('👤') && trimmed.contains('💾'))
}

fn extract_indexer_from_text(text: &str) -> Option<String> {
    for marker in ['⚙', '≡'] {
        if let Some(idx) = text.find(marker) {
            let after = &text[idx + marker.len_utf8()..];
            let cleaned = after
                .trim_start_matches(['\u{fe0f}', ' '])
                .split(['\n', '|', '•', '👤', '💾', '🌐'])
                .next()
                .map(str::trim)
                .unwrap_or_default();
            if !cleaned.is_empty() && cleaned.len() <= 24 {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn short_provider_label(provider: &str, fallback_name: &str) -> String {
    let src = if !provider.trim().is_empty() {
        provider.trim()
    } else {
        fallback_name.lines().next().unwrap_or("Stream").trim()
    };
    let compact = src
        .split_whitespace()
        .next()
        .unwrap_or(src)
        .trim_matches(['[', ']', '(', ')']);
    if compact.chars().count() > 11 {
        let mut s: String = compact.chars().take(10).collect();
        s.push('…');
        s
    } else {
        compact.to_owned()
    }
}

pub fn parse_size_bytes_from_text(text: &str) -> Option<u64> {
    if let Some(idx) = text.find('💾') {
        let after = &text[idx + '💾'.len_utf8()..];
        let segment = after
            .split(['\n', '👤', '👥', '⚙', '≡', '🌐', '|'])
            .next()
            .unwrap_or(after);
        if let Some(bytes) = parse_first_size(segment) {
            return Some(bytes);
        }
    }
    parse_first_size(text)
}

fn parse_first_size(text: &str) -> Option<u64> {
    let words: Vec<&str> = text
        .split(|c: char| {
            c.is_whitespace() || matches!(c, '|' | '/' | '[' | ']' | '(' | ')' | '•' | '·' | ';')
        })
        .filter(|w| !w.is_empty())
        .collect();

    for (i, word) in words.iter().enumerate() {
        // Also inspect dot-separated filename segments (e.g., `Movie.2025.12.4GB.mkv` -> `12.4GB`)
        if let Some(bytes) = parse_size_token(word) {
            return Some(bytes);
        }
        if let Some(bytes) = parse_size_in_dotted_segment(word) {
            return Some(bytes);
        }
        let clean_num = normalize_decimal(word);
        if let Ok(num) = clean_num.parse::<f64>()
            && num > 0.0
            && let Some(unit) = words.get(i + 1)
            && let Some(multiplier) = unit_multiplier(unit)
        {
            return Some((num * multiplier) as u64);
        }
    }
    None
}

fn normalize_decimal(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != ',');
    // Convert comma decimal like `1,92` -> `1.92`, ignoring thousands commas like `1,200`
    if let Some((left, right)) = trimmed.split_once(',')
        && !right.contains(',')
        && right.len() <= 2
    {
        return format!("{left}.{right}");
    }
    trimmed.replace(',', "")
}

fn parse_size_in_dotted_segment(segment: &str) -> Option<u64> {
    if !segment.contains('.') {
        return None;
    }
    let parts: Vec<&str> = segment.split('.').collect();
    for idx in 0..parts.len() {
        if let Some(bytes) = parse_size_token(parts[idx]) {
            return Some(bytes);
        }
        if idx + 1 < parts.len() {
            let joined = format!("{}.{}", parts[idx], parts[idx + 1]);
            if let Some(bytes) = parse_size_token(&joined) {
                return Some(bytes);
            }
        }
    }
    None
}

fn unit_multiplier(raw_unit: &str) -> Option<f64> {
    let cleaned = raw_unit.trim_matches(|c: char| !c.is_alphabetic());
    let norm = normalize_tech_token(cleaned);
    match norm.as_str() {
        "TB" | "TIB" => Some(1_099_511_627_776.0),
        "GB" | "GIB" => Some(1_073_741_824.0),
        "MB" | "MIB" => Some(1_048_576.0),
        "KB" | "KIB" => Some(1_024.0),
        _ => None,
    }
}

fn parse_size_token(token: &str) -> Option<u64> {
    let trimmed = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != ',');
    if trimmed.is_empty() {
        return None;
    }
    let norm = normalize_tech_token(trimmed);
    for (unit, mult) in [
        ("TIB", 1_099_511_627_776.0),
        ("TB", 1_099_511_627_776.0),
        ("GIB", 1_073_741_824.0),
        ("GB", 1_073_741_824.0),
        ("MIB", 1_048_576.0),
        ("MB", 1_048_576.0),
        ("KIB", 1_024.0),
        ("KB", 1_024.0),
    ] {
        if let Some(num_part) = norm.strip_suffix(unit) {
            let num_str = normalize_decimal(num_part);
            if !num_str.is_empty()
                && let Ok(num) = num_str.parse::<f64>()
                && num > 0.0
            {
                return Some((num * mult) as u64);
            }
        }
    }
    None
}

pub fn parse_seeders_from_text(text: &str) -> Option<u32> {
    for emoji in ['👤', '👥', '🌱'] {
        if let Some(idx) = text.find(emoji) {
            let after = &text[idx + emoji.len_utf8()..];
            // Stop at next metadata delimiter/emoji so `"👤 N/A 💾 14.2 GB"` never parses `14`.
            let segment = after
                .split(['\n', '💾', '⚙', '≡', '🌐', '🗓', '📺', '|', '/'])
                .next()
                .unwrap_or_default()
                .trim();
            if let Some(val) = parse_leading_seeder_number(segment) {
                return Some(val);
            }
        }
    }

    let upper = text.to_ascii_uppercase();
    for part in upper.split(['\n', '/', '|', '•', ';']) {
        let tokens: Vec<&str> = part.split_whitespace().collect();
        for (i, token) in tokens.iter().enumerate() {
            // Explicit `S:123` / `SEEDS:123` / `SEEDERS:123`
            if let Some((prefix, rest)) = token.split_once(':') {
                let p = prefix.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                if matches!(p, "S" | "SEEDS" | "SEEDERS")
                    && let Some(val) = parse_leading_seeder_number(rest)
                {
                    return Some(val);
                }
            }

            let clean = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',');
            if matches!(clean, "SEEDS" | "SEEDERS")
                && let Some(next) = tokens.get(i + 1)
                && let Some(val) = parse_leading_seeder_number(next)
            {
                return Some(val);
            }
            if clean.ends_with("SEEDS") || clean.ends_with("SEEDERS") {
                let num_part = clean.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                if let Some(val) = parse_leading_seeder_number(num_part) {
                    return Some(val);
                }
            }
            if let Some(val) = parse_leading_seeder_number(clean)
                && tokens.get(i + 1).is_some_and(|next| {
                    matches!(
                        next.trim_matches(|c: char| !c.is_ascii_alphabetic()),
                        "SEEDS" | "SEEDERS" | "PEERS"
                    )
                })
            {
                return Some(val);
            }
        }
    }
    None
}

fn parse_leading_seeder_number(raw: &str) -> Option<u32> {
    let trimmed = raw.trim_start_matches(|c: char| matches!(c, ':' | ' ' | '\t' | '\u{fe0f}'));
    let first_tok = trimmed.split_whitespace().next()?;
    // Support comma-formatted thousands like `1,420` while rejecting `N/A` or `14.2GB`
    if !first_tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits: String = first_tok
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .filter(char::is_ascii_digit)
        .collect();
    // Reject floats like `14.2`
    let after_digits = first_tok.trim_start_matches(|c: char| c.is_ascii_digit() || c == ',');
    if after_digits.starts_with('.') {
        return None;
    }
    digits.parse::<u32>().ok()
}

pub fn format_size(bytes: u64) -> String {
    let gib = bytes as f64 / 1_073_741_824.0;
    if gib >= 1.0 {
        format!("{:.2} GB", gib)
    } else {
        let mib = bytes as f64 / 1_048_576.0;
        format!("{:.1} MB", mib)
    }
}

pub fn format_stream_description(
    name: &str,
    description: &str,
    size_bytes: Option<u64>,
    seeders: Option<u32>,
) -> String {
    let seeders = seeders
        .or_else(|| parse_seeders_from_text(description))
        .or_else(|| parse_seeders_from_text(name));
    let size_bytes = size_bytes
        .or_else(|| parse_size_bytes_from_text(description))
        .or_else(|| parse_size_bytes_from_text(name));

    let raw_lines: Vec<&str> = description
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if raw_lines.is_empty() {
        let mut stats = Vec::new();
        if let Some(s) = seeders {
            stats.push(format!("👤 {s}"));
        }
        if let Some(sz) = size_bytes {
            stats.push(format!("💾 {}", format_size(sz)));
        }
        return stats.join(" ");
    }

    let mut title_lines = Vec::new();
    let mut meta_lines = Vec::new();

    for line in &raw_lines {
        let is_meta = line.contains('👤')
            || line.contains('👥')
            || line.contains('💾')
            || line.contains('⚙')
            || line.contains('≡')
            || line.contains('🗓')
            || line.contains('📺')
            || line.contains('⚡')
            || line.to_ascii_uppercase().contains("SEEDERS")
            || line.to_ascii_uppercase().contains("SEEDS");
        if is_meta {
            meta_lines.push((*line).to_string());
        } else {
            title_lines.push((*line).to_string());
        }
    }

    let title = if title_lines.is_empty() {
        raw_lines[0].to_string()
    } else {
        title_lines[0].clone()
    };

    let mut meta_line = meta_lines.join(" ");
    let meta_upper = meta_line.to_ascii_uppercase();
    if let Some(s) = seeders
        && !meta_line.contains('👤')
        && !meta_upper.contains("SEED")
    {
        if !meta_line.is_empty() {
            meta_line.push(' ');
        }
        meta_line.push_str(&format!("👤 {s}"));
    }
    if let Some(sz) = size_bytes
        && !meta_line.contains('💾')
        && !meta_upper.contains("GB")
        && !meta_upper.contains("MB")
        && !meta_upper.contains("GIB")
        && !meta_upper.contains("MIB")
    {
        if !meta_line.is_empty() {
            meta_line.push(' ');
        }
        meta_line.push_str(&format!("💾 {}", format_size(sz)));
    }

    if meta_line.is_empty() {
        title
    } else {
        format!("{title}\n{meta_line}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(index: usize, name: &str, size: u64, seeders: u32) -> RankInput {
        RankInput {
            id: index.to_string(),
            name: name.to_owned(),
            description: String::new(),
            addon: "Fixture".to_owned(),
            original_index: index,
            size_bytes: Some(size),
            seeders: Some(seeders),
            debrid: None,
        }
    }

    #[test]
    fn original_mode_exactly_preserves_addon_order_and_never_drops_items() {
        let ranked = rank_streams(
            [
                input(2, "2160p REMUX", 50, 10),
                input(0, "720p WEBRip", 1, 100),
                input(1, "1080p WEB-DL", 2, 50),
            ],
            RankingMode::Original,
            false,
        );
        assert_eq!(
            ranked
                .iter()
                .map(|stream| stream.input.original_index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn quality_mode_never_misclassifies_audio_bitrates_as_8k_or_4k() {
        // `48kHz` and `448kbps` contain `"8K"` and `384kbps` contains `"4K"`,
        // which previously caused 720p streams to beat real 4K streams!
        let s720_48khz = RankInput {
            id: "720-audio".into(),
            name: "[RD+] Torrentio\n720p".into(),
            description: "Show.S01E01.720p.WEB-DL.DDP5.1.48kHz.448kbps.x264".into(),
            addon: "Torrentio".into(),
            original_index: 0,
            size_bytes: Some(900_000_000),
            seeders: Some(400),
            debrid: None,
        };
        let s720_384k = RankInput {
            id: "720-384k".into(),
            name: "[RD+] Torrentio\n720p".into(),
            description: "Show.S01E01.720p.BluRay.AC3.384kbps".into(),
            addon: "Torrentio".into(),
            original_index: 1,
            size_bytes: Some(1_100_000_000),
            seeders: Some(200),
            debrid: None,
        };
        let s4k_dv = RankInput {
            id: "4k-dv".into(),
            name: "[RD+] Torrentio\n4k DV | HDR".into(),
            description: "Show.S01E01.2160p.WEB-DL.HEVC.DV.HDR.Atmos".into(),
            addon: "Torrentio".into(),
            original_index: 2,
            size_bytes: Some(8_000_000_000),
            seeders: Some(50),
            debrid: None,
        };
        let s4k_cyrillic = RankInput {
            id: "4k-ru".into(),
            name: "[RD+] Torrentio".into(),
            description: "Декстер: Воскрешение (2025) 4к WEB-DL 2160р HDR".into(),
            addon: "Torrentio".into(),
            original_index: 3,
            size_bytes: Some(6_000_000_000),
            seeders: Some(30),
            debrid: None,
        };
        let s1080 = RankInput {
            id: "1080".into(),
            name: "[RD+] Torrentio\n1080p".into(),
            description: "Show.S01E01.1080p.BluRay.x265.10bit".into(),
            addon: "Torrentio".into(),
            original_index: 4,
            size_bytes: Some(2_000_000_000),
            seeders: Some(500),
            debrid: None,
        };

        let ranked = rank_streams(
            [s720_48khz, s720_384k, s4k_dv, s4k_cyrillic, s1080],
            RankingMode::Quality,
            false,
        );
        let ids: Vec<&str> = ranked.iter().map(|s| s.input.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["4k-dv", "4k-ru", "1080", "720-384k", "720-audio"]
        );
        assert_eq!(ranked[0].parsed.quality_height, Some(2160));
        assert_eq!(ranked[1].parsed.quality_height, Some(2160));
        assert_eq!(ranked[2].parsed.quality_height, Some(1080));
        assert_eq!(ranked[3].parsed.quality_height, Some(720));
        assert_eq!(ranked[4].parsed.quality_height, Some(720));
    }

    #[test]
    fn quality_mode_strictly_orders_4k_above_1080p_and_prefers_cached_dv_remux() {
        let s1080_high_seeds = RankInput {
            id: "1080-seeds".into(),
            name: "[RD+] Torrentio\n1080p".into(),
            description: "Show.S01E01.1080p.BluRay.x265 👤 900 💾 2.0 GB".into(),
            addon: "Torrentio".into(),
            original_index: 0,
            size_bytes: None,
            seeders: None,
            debrid: None,
        };
        let s4k_uncached = RankInput {
            id: "4k-uncached".into(),
            name: "[RD download]\n4k".into(),
            description: "Show.S01E01.2160p.WEB-DL.HEVC 💾 6.0 GB".into(),
            addon: "Torrentio".into(),
            original_index: 1,
            size_bytes: None,
            seeders: None,
            debrid: None,
        };
        let s4k_cached_dv = RankInput {
            id: "4k-cached-dv".into(),
            name: "[RD+] Torrentio\n4k DV | HDR".into(),
            description: "Show.S01E01.2160p.WEB-DL.DV.HDR.Atmos 💾 7.5 GB".into(),
            addon: "Torrentio".into(),
            original_index: 2,
            size_bytes: None,
            seeders: None,
            debrid: None,
        };

        let quality = rank_streams(
            [
                s1080_high_seeds.clone(),
                s4k_uncached.clone(),
                s4k_cached_dv.clone(),
            ],
            RankingMode::Quality,
            false,
        );
        assert_eq!(
            quality.iter().map(|s| s.input.id.as_str()).collect::<Vec<_>>(),
            vec!["4k-cached-dv", "4k-uncached", "1080-seeds"]
        );

        let smart = rank_streams(
            [s1080_high_seeds, s4k_uncached, s4k_cached_dv],
            RankingMode::Smart,
            false,
        );
        assert_eq!(smart[0].input.id, "4k-cached-dv");
        assert!(smart[0].parsed.cached_debrid);
    }

    #[test]
    fn smallest_and_seeders_modes_sort_accurately() {
        let a = input(0, "4K WEB-DL", 10_000_000_000, 12);
        let b = input(1, "1080p WEB-DL", 1_500_000_000, 455);
        let c = input(2, "720p WEBRip", 600_000_000, 88);

        let smallest = rank_streams([a.clone(), b.clone(), c.clone()], RankingMode::Smallest, false);
        assert_eq!(
            smallest.iter().map(|s| s.input.original_index).collect::<Vec<_>>(),
            vec![2, 1, 0]
        );

        let seeders = rank_streams([a, b, c], RankingMode::Seeders, false);
        assert_eq!(
            seeders.iter().map(|s| s.input.original_index).collect::<Vec<_>>(),
            vec![1, 2, 0]
        );
    }

    #[test]
    fn smart_ranking_is_deterministic_and_uses_original_order_as_final_tie_breaker() {
        let fixture = [
            input(1, "1080p WEB-DL x265", 2_000_000_000, 50),
            input(0, "1080p WEB-DL x265", 2_000_000_000, 50),
        ];
        let first = rank_streams(fixture.clone(), RankingMode::Smart, false);
        let second = rank_streams(fixture, RankingMode::Smart, false);
        assert_eq!(first, second);
        assert_eq!(first[0].input.original_index, 0);
    }

    #[test]
    fn suspicious_streams_are_hidden_without_false_positives_on_normal_titles() {
        let fake = input(0, "2160p FAKE install codec", 1, 9999);
        assert!(rank_streams([fake.clone()], RankingMode::Smart, false).is_empty());
        let visible = rank_streams([fake], RankingMode::Smart, true);
        assert!(visible[0].filtered);

        let legitimate = input(1, "El Camino 1080p BluRay - Scam 1992 Deepfake", 2_000_000_000, 50);
        let ranked = rank_streams([legitimate], RankingMode::Smart, false);
        assert_eq!(ranked.len(), 1);
        assert!(!ranked[0].filtered);
        assert_eq!(ranked[0].parsed.source.as_deref(), Some("BluRay"));
    }

    #[test]
    fn provider_outage_is_neutral() {
        let mut unavailable = input(0, "1080p", 2_000_000_000, 20);
        unavailable.debrid = Some(DebridAvailability::ProviderUnavailable);
        let mut unknown = unavailable.clone();
        unknown.debrid = Some(DebridAvailability::Unknown);
        assert_eq!(
            rank_streams([unavailable], RankingMode::Smart, false)[0].score,
            rank_streams([unknown], RankingMode::Smart, false)[0].score
        );
    }

    #[test]
    fn parses_seeders_and_size_correctly() {
        let desc = "Musafir.Cafe.2026.S01.1080p.NF.WEB-DL.Multi..DD+.5.1.Atmos.x264-KiN\nMusafir Cafe-S01E01-Arrival.1080p.Multi.WEB-DL.DD+.5.1.Atmos.x264-KiN..mkv\n👤 5 💾 1.24 GB ≡ EZTV";
        assert_eq!(parse_seeders_from_text(desc), Some(5));
        assert_eq!(
            parse_size_bytes_from_text(desc),
            Some((1.24 * 1_073_741_824.0) as u64)
        );

        // Comma-formatted seeders and N/A guard
        assert_eq!(parse_seeders_from_text("👤 1,420 💾 4.50 GB"), Some(1420));
        assert_eq!(parse_seeders_from_text("👤 N/A 💾 14.2 GB"), None);
        assert_eq!(parse_seeders_from_text("Show S 01 E 02 1080p"), None);

        // Dotted filename sizes & comma decimals
        assert_eq!(
            parse_size_bytes_from_text("Show.2025.12.4GB.mkv"),
            Some((12.4 * 1_073_741_824.0) as u64)
        );
        assert_eq!(
            parse_size_bytes_from_text("💾 1,92 GB"),
            Some((1.92 * 1_073_741_824.0) as u64)
        );

        let formatted = format_stream_description("Torrentio 1080p", desc, None, None);
        assert!(formatted.contains("👤 5"));
        assert!(formatted.contains("💾 1.24 GB"));
        assert_eq!(formatted.lines().count(), 2);
    }

    #[test]
    fn ensures_seeds_and_size_when_only_in_behavior_hints() {
        let formatted = format_stream_description(
            "HTTP Stream",
            "Big Buck Bunny 1080p",
            Some(1_331_691_520),
            Some(12),
        );
        assert!(formatted.contains("👤 12"));
        assert!(formatted.contains("💾 1.24 GB"));
        assert_eq!(formatted.lines().count(), 2);
    }

    #[test]
    fn explicit_resolution_beats_uhd_disc_source_tag() {
        let uhd_1080p = input(0, "Dune.2021.UHD.BluRay.1080p.DDP5.1.x265", 4_000_000_000, 40);
        let parsed = parse_stream(&uhd_1080p);
        assert_eq!(parsed.quality_height, Some(1080));

        let standalone_uhd = input(1, "Dune.2021.UHD.BluRay.REMUX", 55_000_000_000, 120);
        let parsed_uhd = parse_stream(&standalone_uhd);
        assert_eq!(parsed_uhd.quality_height, Some(2160));
    }
}
