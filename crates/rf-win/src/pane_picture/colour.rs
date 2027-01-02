// The display name is for the properties row only. Never use it to decide whether to convert pixels.
pub(crate) fn number(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..)?.get(..4)?.try_into().ok()?) as usize)
}

pub(super) fn icc_name(data: &[u8]) -> Option<String> {
    let data = data.get(..number(data, 0)?)?;
    if data.get(36..40)? != b"acsp" {
        return None;
    }
    let tags = data.get(132..)?.chunks_exact(12).take(number(data, 128)?.min(4096));
    let desc = tags.into_iter().find(|tag| &tag[..4] == b"desc")?;
    let value = data.get(number(desc, 4)?..)?.get(..number(desc, 8)?)?;
    let text = match value.get(..4)? {
        b"desc" => {
            let bytes = value.get(12..)?.get(..number(value, 8)?)?;
            std::str::from_utf8(bytes.get(..bytes.len().min(128))?).ok()?.to_owned()
        }
        b"mluc" if number(value, 8)? > 0 && number(value, 12)? == 12 => {
            // ICC v4. The first record is the default localised name.
            let bytes = value.get(number(value, 24)?..)?.get(..number(value, 20)?)?;
            if bytes.len() % 2 != 0 {
                return None;
            }
            let words: Vec<_> = bytes.chunks_exact(2).take(128).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
            String::from_utf16(&words).ok()?
        }
        _ => return None,
    };
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| format!("{text} (ICC)"))
}

// Only walk complete boxes. Searching for a colr byte sequence could label a photo with
// its thumbnail's profile or even a string from XMP. Skip unsupported box layouts.
pub(crate) fn next_box<'a>(data: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let len = number(data, 0)?;
    let (item, rest) = data.split_at_checked(len)?;
    *data = rest;
    Some((item.get(4..8)?, item.get(8..)?))
}

pub(crate) fn child<'a>(mut data: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    while let Some((name, payload)) = next_box(&mut data) {
        if name == kind {
            return Some(payload);
        }
    }
    None
}

// For still AVIF / HEIF, follow the primary item's property indices (one-based). Gives the item's
// number and its properties in the order of the file.
pub(crate) fn primary_properties(meta: &[u8]) -> Option<(usize, Vec<(&[u8], &[u8])>)> {
    let pitm = child(meta, b"pitm")?;
    let id = item_id(pitm.get(4..)?, *pitm.first()?)?;
    let iprp = child(meta, b"iprp")?;
    let mut props = child(iprp, b"ipco")?;
    let ipma = child(iprp, b"ipma")?;
    let version = *ipma.first()?;
    if version > 1 || number(ipma, 0)? & 0xffffff > 1 {
        return None;
    }
    let width = if ipma[3] == 1 { 2 } else { 1 };
    let mut entries = ipma.get(8..)?;
    for _ in 0..number(ipma, 4)? {
        let item = item_id(entries, version)?;
        let (count, tail) = entries.get(if version == 0 { 2.. } else { 4.. })?.split_first()?;
        let (indices, rest) = tail.split_at_checked(*count as usize * width)?;
        entries = rest;
        if item != id {
            continue;
        }
        let mut linked = indices.chunks_exact(width).map(|n| match n {
            [v] => u16::from(v & 127),
            [hi, lo] => u16::from_be_bytes([hi & 127, *lo]),
            _ => 0,
        }).collect::<Vec<_>>();
        linked.sort_unstable();
        let mut found = Vec::new();
        for index in 1..=linked.last().copied()? {
            if props.is_empty() {
                break;
            }
            let property = next_box(&mut props)?;
            if linked.binary_search(&index).is_ok() {
                found.push(property);
            }
        }
        return Some((id, found));
    }
    None
}

pub(crate) fn item_id(bytes: &[u8], version: u8) -> Option<usize> {
    match version {
        0 => Some(u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?) as usize),
        1 => number(bytes, 0),
        _ => None,
    }
}

pub(super) fn primary_colour(data: &[u8]) -> Option<String> {
    let mut colour = None;
    for (kind, value) in primary_properties(child(data, b"meta")?.get(4..)?)?.1 {
        if kind != b"colr" {
            continue;
        }
        match value.get(..4)? {
            b"prof" | b"rICC" => return icc_name(&value[4..]),
            b"nclx" if value.len() >= 11 => {
                let p = u16::from_be_bytes([value[4], value[5]]);
                let t = u16::from_be_bytes([value[6], value[7]]);
                colour = Some(match (p, t) {
                    (12, 13) => "Display P3 (CICP)".to_owned(),
                    (1, 13) => "sRGB (CICP)".to_owned(),
                    (9, 16) => "BT.2020 / PQ (CICP)".to_owned(),
                    (9, 18) => "BT.2020 / HLG (CICP)".to_owned(),
                    _ => format!("CICP {p} / {t} / {}", u16::from_be_bytes([value[8], value[9]])),
                });
            }
            _ => {}
        }
    }
    colour
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_icc_description_types_and_rejects_invalid_offsets() {
        let mut profile = vec![0u8; 176];
        profile[0..4].copy_from_slice(&176u32.to_be_bytes());
        profile[36..40].copy_from_slice(b"acsp");
        profile[131] = 1;
        profile[132..136].copy_from_slice(b"desc");
        profile[139] = 144;
        profile[143] = 32;
        profile[144..148].copy_from_slice(b"desc");
        profile[155] = 3;
        profile[156..158].copy_from_slice(b"P3");
        assert_eq!(icc_name(&profile).as_deref(), Some("P3 (ICC)"));
        profile[144..148].copy_from_slice(b"mluc");
        profile[155] = 1;
        profile[156..160].copy_from_slice(&12u32.to_be_bytes());
        profile[167] = 4;
        profile[171] = 28;
        profile[172..].copy_from_slice(b"\0P\x003");
        assert_eq!(icc_name(&profile).as_deref(), Some("P3 (ICC)"));
        profile[168] = 255;
        assert_eq!(icc_name(&profile), None);
    }

    #[test]
    fn only_the_primary_image_supplies_the_colour() {
        fn boxed(kind: &[u8], payload: &[u8]) -> Vec<u8> {
            [&((payload.len() + 8) as u32).to_be_bytes()[..], kind, payload].concat()
        }
        let prop = boxed(b"colr", b"nclx\0\x0c\0\x0d\0\x06\x80");
        let ipco = boxed(b"ipco", &prop);
        let ipma = boxed(b"ipma", &[0,0,0,0, 0,0,0,2, 0,1,1,129, 0,2,0]);
        let iprp = boxed(b"iprp", &[ipco, ipma].concat());
        let image = |id| boxed(b"meta", &[vec![0; 4], boxed(b"pitm", &[0,0,0,0,0,id]), iprp.clone()].concat());
        assert_eq!(primary_colour(&image(1)).as_deref(), Some("Display P3 (CICP)"));
        assert_eq!(primary_colour(&image(2)), None);
        assert_eq!(primary_colour(&image(1)[..20]), None);
        let mut properties = boxed(b"free", &[]).repeat(127);
        properties.extend(prop);
        let wide = |hi| {
            let ipma = boxed(b"ipma", &[1,0,0,1, 0,0,0,1, 0,hi,0,1, 1,128,128]);
            let iprp = boxed(b"iprp", &[boxed(b"ipco", &properties), ipma].concat());
            boxed(b"meta", &[vec![0; 4], boxed(b"pitm", &[1,0,0,0,0,1,0,1]), iprp].concat())
        };
        assert_eq!(primary_colour(&wide(1)).as_deref(), Some("Display P3 (CICP)"));
        assert_eq!(primary_colour(&wide(0)), None);
    }
}
