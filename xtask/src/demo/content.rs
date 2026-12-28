//! The sample files the demo accounts start with: documents, data, code and
//! small generated pictures, so every preview and file kind has something to show.

use super::office::{docx, pdf, pptx, xlsx};

/// One file to upload, in a folder path relative to the account's root.
pub struct Sample {
    pub dir: &'static str,
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

fn text(dir: &'static str, name: &'static str, body: &str) -> Sample {
    Sample { dir, name, bytes: body.as_bytes().to_vec() }
}

fn picture(dir: &'static str, name: &'static str, pixel: fn(u32, u32) -> [u8; 3]) -> Sample {
    Sample { dir, name, bytes: png(320, 200, pixel) }
}

/// The first user's files: one of each kind, a nested project and a file to trash.
pub fn admin_files() -> Vec<Sample> {
    vec![
        text("", "Welcome.md", WELCOME),
        text("", "Old draft.txt", "An early draft, moved to the trash by the demo seed.\n"),
        text("Documents", "Quarterly report.md", REPORT),
        Sample { dir: "Documents", name: "Letter.docx", bytes: docx("A letter from the demo", LETTER) },
        text("Documents", "Meeting notes.txt", NOTES),
        text("Documents", "Budget 2026.csv", BUDGET),
        Sample { dir: "Documents", name: "Costs.xlsx", bytes: xlsx("Costs", COSTS) },
        Sample { dir: "Documents", name: "Kickoff.pptx", bytes: pptx(KICKOFF) },
        Sample { dir: "Documents", name: "Lease.pdf", bytes: pdf(LEASE) },
        text("Documents/Archive", "2025 summary.txt", "Revenue grew 18% and the team doubled.\n"),
        picture("Photos", "Sunset.png", |x, y| [255, (120 + y / 2) as u8, (40 + x / 4) as u8]),
        picture("Photos", "Ocean.png", |x, y| [(20 + y / 4) as u8, (90 + x / 4) as u8, 200]),
        picture("Photos", "Forest.png", |x, y| [(30 + (x ^ y) % 40) as u8, (110 + y / 3) as u8, 50]),
        text("Projects/Website", "index.html", SITE_HTML),
        text("Projects/Website", "style.css", "body { font-family: sans-serif; margin: 2rem; }\n"),
        text("Projects/Website", "app.js", "document.querySelector('h1').textContent += '!';\n"),
        text("Projects", "settings.json", "{\n  \"name\": \"demo\",\n  \"version\": 1,\n  \"tags\": [\"sample\"]\n}\n"),
        text("Projects", "main.rs", "fn main() {\n    println!(\"Hello from the demo\");\n}\n"),
    ]
}

/// The second account's files, so the users list and storage show more than one owner.
pub fn member_files() -> Vec<Sample> {
    vec![
        text("Travel", "Itinerary.md", "# Lisbon\n\n- Day 1: Alfama\n- Day 2: Belem\n- Day 3: Sintra\n"),
        text("Travel", "Packing list.txt", "Passport\nCharger\nWalking shoes\n"),
        text("Recipes", "Pancakes.md", "# Pancakes\n\n200 g flour, 2 eggs, 300 ml milk.\n"),
        picture("Travel", "Tram.png", |x, y| [250, (200 - y / 2) as u8, (x / 2) as u8]),
    ]
}

const WELCOME: &str = "# Welcome to the TMA Cloud demo\n\n\
This account was filled by `cargo xtask demo`. Browse the folders, open the \
pictures, star and share files, and try Settings: everything here is a real \
server with a real database and bucket, and it can be wiped and seeded again.\n";

const REPORT: &str = "# Quarterly report\n\n## Highlights\n\n\
- 1,240 active users (+12%)\n- Storage used: 3.1 TB\n- Uptime: 99.98%\n\n\
## Next quarter\n\nShip Cloud Drive on Linux and macOS.\n";

/// In several languages, each with one misspelled word for the editor to underline.
const LETTER: &[(&str, &str)] = &[
    ("en-US", "Open this file in the browser: it is a Word document, and one word in it is mispelled."),
    ("es-ES", "Muchas gracias por su carta; la respuesta llegar\u{e1} ma\u{f1}anna."),
    ("fr-FR", "Nous vous remercions de votre lettre et vous r\u{e9}pondrons demmain."),
];

const COSTS: &[&[&str]] = &[
    &["Category", "Q1", "Q2", "Half year"],
    &["Hosting", "1200", "1250", "=B2+C2"],
    &["Storage", "800", "820", "=B3+C3"],
    &["Total", "=SUM(B2:B3)", "=SUM(C2:C3)", "=SUM(D2:D3)"],
];

const KICKOFF: &[&str] = &["Kickoff \u{1f680}", "What we build this quarter", "Questions?"];

const LEASE: &[&str] = &[
    "Lease agreement",
    "The demo rents one shelf in the server room to its files.",
    "The rent is one backup a day.",
    "Signed:",
];

const NOTES: &str = "Weekly sync, Monday\n\n\
- Sam: finish the share dialog\n- Jordan: storage limits for teams\n- Alex: release 4.2\n";

const BUDGET: &str = "Category,Q1,Q2,Q3,Q4\nHosting,1200,1250,1300,1400\n\
Storage,800,820,900,950\nSupport,400,400,450,450\n";

const SITE_HTML: &str = "<!doctype html>\n<html>\n<head>\n<link rel=\"stylesheet\" href=\"style.css\">\n</head>\n\
<body>\n<h1>Demo site</h1>\n<script src=\"app.js\"></script>\n</body>\n</html>\n";

/// A truecolour PNG with stored (uncompressed) deflate blocks: tiny code, valid file.
pub fn png(width: u32, height: u32, pixel: fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(((width * 3 + 1) * height) as usize);
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.extend(pixel(x, y));
        }
    }
    let mut ihdr = Vec::new();
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(kind);
    out.extend(data);
    let crc = crc32(&out[start..]);
    out.extend(crc.to_be_bytes());
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = data.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        let len = block.len() as u16;
        out.push(u8::from(i + 1 == blocks.len()));
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend(*block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend(((b << 16) | a).to_be_bytes());
    out
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_is_well_formed() {
        let image = png(2, 2, |_, _| [1, 2, 3]);
        assert!(image.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(image.ends_with(&[0xae, 0x42, 0x60, 0x82]));
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn sample_paths_are_unique() {
        let mut paths: Vec<String> =
            admin_files().iter().chain(member_files().iter()).map(|s| format!("{}/{}", s.dir, s.name)).collect();
        let total = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), total);
    }
}
