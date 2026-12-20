/// Each entry changes the first pad's held switches at a zero-based field.
pub fn script(text: Option<&String>) -> Result<Vec<(u32, u16)>, &'static str> {
    let Some(text) = text else {
        return Ok(Vec::new());
    };
    text.split(',')
        .map(|entry| {
            let (field, mask) = entry.split_once(':').ok_or("expected FIELD:BUTTONS")?;
            Ok((
                field.parse().map_err(|_| "invalid field")?,
                u16::from_str_radix(mask, 16).map_err(|_| "invalid button mask")?,
            ))
        })
        .collect()
}
