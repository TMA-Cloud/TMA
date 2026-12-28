//! Small Word, Excel, PowerPoint and PDF files: the parts their apps ask for, the first three in a ZIP without
//! compression.

use super::content::crc32;

const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const OFFICE: &str = "http://schemas.openxmlformats.org";

/// The list of what each part is, from `(part, content type)`.
fn types(parts: &[(&str, &str)]) -> String {
    let parts: String = parts
        .iter()
        .map(|(part, kind)| {
            let kind = format!("application/vnd.openxmlformats-officedocument.{kind}+xml");
            format!(r#"<Override PartName="/{part}" ContentType="{kind}"/>"#)
        })
        .collect();
    format!(
        r#"{XML}<Types xmlns="{OFFICE}/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>{parts}</Types>"#
    )
}

/// Links to other parts, from `(kind, target)`; the first is `rId1`.
fn rels(links: &[(&str, &str)]) -> String {
    let links: String = links
        .iter()
        .enumerate()
        .map(|(i, (kind, target))| {
            let id = i + 1;
            format!(r#"<Relationship Id="rId{id}" Type="{OFFICE}/officeDocument/2006/relationships/{kind}" Target="{target}"/>"#)
        })
        .collect();
    format!(r#"{XML}<Relationships xmlns="{OFFICE}/package/2006/relationships">{links}</Relationships>"#)
}

/// A document of a title and paragraphs, each with the language it is written in.
pub fn docx(title: &str, paragraphs: &[(&str, &str)]) -> Vec<u8> {
    let mut body = format!(r#"<w:p><w:r><w:rPr><w:b/><w:sz w:val="36"/></w:rPr><w:t>{title}</w:t></w:r></w:p>"#);
    for (language, text) in paragraphs {
        body.push_str(&format!(
            r#"<w:p><w:r><w:rPr><w:lang w:val="{language}"/></w:rPr><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#
        ));
    }
    let document = format!(
        r#"{XML}<w:document xmlns:w="{OFFICE}/wordprocessingml/2006/main"><w:body>{body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>"#
    );
    zip(&[
        ("[Content_Types].xml", &types(&[("word/document.xml", "wordprocessingml.document.main")])),
        ("_rels/.rels", &rels(&[("officeDocument", "word/document.xml")])),
        ("word/document.xml", &document),
    ])
}

/// A workbook of one sheet. A cell is a number, a formula (`=B2+B3`) or a text.
pub fn xlsx(sheet: &str, rows: &[&[&str]]) -> Vec<u8> {
    let cell = |value: &str| match value.strip_prefix('=') {
        Some(formula) => format!("<c><f>{formula}</f></c>"),
        None if value.parse::<f64>().is_ok() => format!("<c><v>{value}</v></c>"),
        None => format!(r#"<c t="inlineStr"><is><t>{value}</t></is></c>"#),
    };
    let rows: String = rows
        .iter()
        .map(|row| format!("<row>{}</row>", row.iter().map(|value| cell(value)).collect::<String>()))
        .collect();
    let main = format!(r#"xmlns="{OFFICE}/spreadsheetml/2006/main""#);
    let workbook = format!(
        r#"{XML}<workbook {main} xmlns:r="{OFFICE}/officeDocument/2006/relationships"><sheets><sheet name="{sheet}" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let styles = r#"<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="1"><fill><patternFill patternType="none"/></fill></fills><borders count="1"><border/></borders><cellStyleXfs count="1"><xf/></cellStyleXfs><cellXfs count="1"><xf/></cellXfs>"#;
    zip(&[
        (
            "[Content_Types].xml",
            &types(&[
                ("xl/workbook.xml", "spreadsheetml.sheet.main"),
                ("xl/worksheets/sheet1.xml", "spreadsheetml.worksheet"),
                ("xl/styles.xml", "spreadsheetml.styles"),
            ]),
        ),
        ("_rels/.rels", &rels(&[("officeDocument", "xl/workbook.xml")])),
        ("xl/workbook.xml", &workbook),
        ("xl/_rels/workbook.xml.rels", &rels(&[("worksheet", "worksheets/sheet1.xml"), ("styles", "styles.xml")])),
        ("xl/worksheets/sheet1.xml", &format!("{XML}<worksheet {main}><sheetData>{rows}</sheetData></worksheet>")),
        ("xl/styles.xml", &format!("{XML}<styleSheet {main}>{styles}</styleSheet>")),
    ])
}

/// A presentation with one line of large text on each slide.
pub fn pptx(slides: &[&str]) -> Vec<u8> {
    let main = format!(
        r#"xmlns:p="{OFFICE}/presentationml/2006/main" xmlns:a="{OFFICE}/drawingml/2006/main" xmlns:r="{OFFICE}/officeDocument/2006/relationships""#
    );
    let page = |kind: &str, inside: &str, after: &str| {
        format!(
            r#"{XML}<p:{kind} {main}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{inside}</p:spTree></p:cSld>{after}</p:{kind}>"#
        )
    };
    let (master, layout) = ("ppt/slideMasters/slideMaster1.xml", "ppt/slideLayouts/slideLayout1.xml");
    let mut kinds = vec![
        ("ppt/presentation.xml".to_owned(), "presentationml.presentation.main"),
        (master.to_owned(), "presentationml.slideMaster"),
        (layout.to_owned(), "presentationml.slideLayout"),
        ("ppt/theme/theme1.xml".to_owned(), "theme"),
    ];
    let mut links = vec![("slideMaster", "slideMasters/slideMaster1.xml".to_owned())];
    let (mut parts, mut ids) = (Vec::new(), String::new());
    for (i, text) in slides.iter().enumerate() {
        let name = format!("slides/slide{}.xml", i + 1);
        ids.push_str(&format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, i + 2));
        let text = format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Text"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="1000000" y="1500000"/><a:ext cx="10192000" cy="3800000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/><a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US" sz="4000"/><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
        );
        parts.push((format!("ppt/{name}"), page("sld", &text, "")));
        let up = rels(&[("slideLayout", "../slideLayouts/slideLayout1.xml")]);
        parts.push((format!("ppt/slides/_rels/slide{}.xml.rels", i + 1), up));
        kinds.push((format!("ppt/{name}"), "presentationml.slide"));
        links.push(("slide", name));
    }
    let map = r#"<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>"#;
    let presentation = format!(
        r#"{XML}<p:presentation {main}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst><p:sldIdLst>{ids}</p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#
    );
    let kinds: Vec<_> = kinds.iter().map(|(part, kind)| (part.as_str(), *kind)).collect();
    let links: Vec<_> = links.iter().map(|(kind, target)| (*kind, target.as_str())).collect();
    let above = rels(&[("slideLayout", "../slideLayouts/slideLayout1.xml"), ("theme", "../theme/theme1.xml")]);
    parts.extend([
        ("[Content_Types].xml".to_owned(), types(&kinds)),
        ("_rels/.rels".to_owned(), rels(&[("officeDocument", "ppt/presentation.xml")])),
        ("ppt/presentation.xml".to_owned(), presentation),
        ("ppt/_rels/presentation.xml.rels".to_owned(), rels(&links)),
        (master.to_owned(), page("sldMaster", "", map)),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels".to_owned(), above),
        (layout.to_owned(), page("sldLayout", "", "")),
        (
            "ppt/slideLayouts/_rels/slideLayout1.xml.rels".to_owned(),
            rels(&[("slideMaster", "../slideMasters/slideMaster1.xml")]),
        ),
        ("ppt/theme/theme1.xml".to_owned(), theme()),
    ]);
    zip(&parts.iter().map(|(name, data)| (name.as_str(), data.as_str())).collect::<Vec<_>>())
}

/// Black on white in Calibri: a presentation has to bring a whole theme.
fn theme() -> String {
    let colors: String = [
        ("dk1", "000000"),
        ("lt1", "FFFFFF"),
        ("dk2", "44546A"),
        ("lt2", "E7E6E6"),
        ("accent1", "4472C4"),
        ("accent2", "ED7D31"),
        ("accent3", "A5A5A5"),
        ("accent4", "FFC000"),
        ("accent5", "5B9BD5"),
        ("accent6", "70AD47"),
        ("hlink", "0563C1"),
        ("folHlink", "954F72"),
    ]
    .map(|(name, color)| format!(r#"<a:{name}><a:srgbClr val="{color}"/></a:{name}>"#))
    .concat();
    let font = r#"<a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/>"#;
    let fill = r#"<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>"#;
    let (fills, lines) = (fill.repeat(3), format!("<a:ln>{fill}</a:ln>").repeat(3));
    let effects = "<a:effectStyle><a:effectLst/></a:effectStyle>".repeat(3);
    format!(
        r#"{XML}<a:theme xmlns:a="{OFFICE}/drawingml/2006/main" name="Demo"><a:themeElements><a:clrScheme name="Demo">{colors}</a:clrScheme><a:fontScheme name="Demo"><a:majorFont>{font}</a:majorFont><a:minorFont>{font}</a:minorFont></a:fontScheme><a:fmtScheme name="Demo"><a:fillStyleLst>{fills}</a:fillStyleLst><a:lnStyleLst>{lines}</a:lnStyleLst><a:effectStyleLst>{effects}</a:effectStyleLst><a:bgFillStyleLst>{fills}</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>"#
    )
}

/// One page of plain English lines, the first of them large. Brackets and backslashes would need escaping.
pub fn pdf(lines: &[&str]) -> Vec<u8> {
    let text: String = lines
        .iter()
        .enumerate()
        .map(|(i, line)| format!("/F1 {} Tf ({line}) Tj 0 -32 Td ", if i == 0 { 24 } else { 13 }))
        .collect();
    let drawing = format!("BT 72 720 Td {text}ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()),
    ];
    let (mut out, mut places) = ("%PDF-1.7\n".to_owned(), "0000000000 65535 f \n".to_owned());
    for (i, object) in objects.iter().enumerate() {
        places.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let (table, count) = (out.len(), objects.len() + 1);
    out.push_str(&format!(
        "xref\n0 {count}\n{places}trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n"
    ));
    out.into_bytes()
}

fn zip(parts: &[(&str, &str)]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // Version 2.0, no flags, stored, 1 January 1980, checksum, both sizes, name length, no extra.
        let mut about = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        about.extend(crc32(data.as_bytes()).to_le_bytes());
        about.extend((data.len() as u32).to_le_bytes());
        about.extend((data.len() as u32).to_le_bytes());
        about.extend((name.len() as u16).to_le_bytes());
        about.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&about);
        out.extend(name.as_bytes());
        out.extend(data.as_bytes());
        directory.extend(b"PK\x01\x02\x14\x00");
        directory.extend(&about);
        directory.extend([0; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, (parts.len() as u16).to_le_bytes());
    out.extend(&directory);
    out.extend(b"PK\x05\x06\x00\x00\x00\x00");
    out.extend(count);
    out.extend(count);
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}
