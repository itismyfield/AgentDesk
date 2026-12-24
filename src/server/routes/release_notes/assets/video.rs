type Element<'a> = (u32, &'a [u8]);
type Decode = for<'a> fn(&mut &'a [u8]) -> Option<Element<'a>>;

fn take<'a>(input: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, tail) = (*input).split_at_checked(len)?;
    *input = tail;
    Some(head)
}

fn element_at(input: &[u8], decode: Decode, path: &[u32], accepts: fn(&[u8]) -> bool) -> bool {
    let Some((&tag, next)) = path.split_first() else {
        return accepts(input);
    };
    let mut bytes = input;
    let mut found = false;
    while !bytes.is_empty() {
        let Some((id, body)) = decode(&mut bytes) else {
            return false;
        };
        if id == tag && !found {
            found = element_at(body, decode, next, accepts);
        }
    }
    found
}

fn iso_box<'a>(bytes: &mut &'a [u8]) -> Option<Element<'a>> {
    let remaining = bytes.len();
    let size = u32::from_be_bytes(take(bytes, 4)?.try_into().ok()?);
    let name = u32::from_be_bytes(take(bytes, 4)?.try_into().ok()?);
    let (size, header) = match size {
        0 => (remaining, 8),
        1 => (
            usize::try_from(u64::from_be_bytes(take(bytes, 8)?.try_into().ok()?)).ok()?,
            16,
        ),
        n => (usize::try_from(n).ok()?, 8),
    };
    Some((name, take(bytes, size.checked_sub(header)?)?))
}

fn mp4_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        b"isom" | b"mp41" | b"mp42" | b"avc1" | b"dash" | b"M4V "
    ) || matches!(brand, [b'i', b's', b'o', b'2'..=b'9'])
}

pub(super) fn mp4(mut bytes: &[u8]) -> bool {
    let Some((kind, file_type)) = iso_box(&mut bytes) else {
        return false;
    };
    if kind != u32::from_be_bytes(*b"ftyp")
        || file_type.len() < 8
        || !file_type.len().is_multiple_of(4)
        || !(mp4_brand(&file_type[..4]) || file_type[8..].chunks_exact(4).any(mp4_brand))
    {
        return false;
    }
    let track = [*b"moov", *b"trak", *b"mdia", *b"hdlr"].map(u32::from_be_bytes);
    element_at(bytes, iso_box, &track, |data| {
        data.get(8..12) == Some(&b"vide"[..])
    }) && element_at(bytes, iso_box, &[u32::from_be_bytes(*b"mdat")], |data| {
        !data.is_empty()
    })
}

fn vint(bytes: &mut &[u8], max: usize) -> Option<(u64, usize)> {
    let width = bytes.first()?.leading_zeros() as usize + 1;
    if width > max {
        return None;
    }
    Some((
        take(bytes, width)?
            .iter()
            .fold(0, |n, b| (n << 8) | u64::from(*b)),
        width,
    ))
}

const SEGMENT: u32 = 0x18538067;
const CLUSTER: u32 = 0x1F43B675;

fn ebml<'a>(bytes: &mut &'a [u8]) -> Option<Element<'a>> {
    let id = u32::try_from(vint(bytes, 4)?.0).ok()?;
    let (size, width) = vint(bytes, 8)?;
    let mask = (1_u64 << (7 * width)) - 1;
    let size = size & mask;
    let len = if size != mask {
        usize::try_from(size).ok()?
    } else if matches!(id, SEGMENT | CLUSTER) {
        bytes.len()
    } else {
        return None;
    };
    Some((id, take(bytes, len)?))
}

pub(super) fn webm(mut bytes: &[u8]) -> bool {
    let Some((0x1A45DFA3, header)) = ebml(&mut bytes) else {
        return false;
    };
    let Some((SEGMENT, segment)) = ebml(&mut bytes) else {
        return false;
    };
    bytes.is_empty()
        && element_at(header, ebml, &[0x4282], |v| v == b"webm")
        && element_at(segment, ebml, &[0x1654AE6B, 0xAE], |entry| {
            element_at(entry, ebml, &[0x83], |v| {
                (1..=8).contains(&v.len())
                    && v.last() == Some(&1)
                    && v[..v.len() - 1].iter().all(|b| *b == 0)
            }) && element_at(entry, ebml, &[0x86], |v| {
                matches!(v, b"V_VP8" | b"V_VP9" | b"V_AV1")
            })
        })
        && (element_at(segment, ebml, &[CLUSTER, 0xA3], |v| v.len() > 4)
            || element_at(segment, ebml, &[CLUSTER, 0xA0, 0xA1], |v| v.len() > 4))
}
