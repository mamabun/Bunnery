//! Common EXIF fields shown in the viewer info panel.

use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct ExifInfo {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub date_taken: Option<String>,
    pub exposure: Option<String>,
    pub aperture: Option<String>,
    pub iso: Option<String>,
    pub focal_length: Option<String>,
    pub exposure_bias: Option<String>,
    pub flash: Option<String>,
    pub white_balance: Option<String>,
    pub software: Option<String>,
    pub artist: Option<String>,
    pub copyright: Option<String>,
}

impl ExifInfo {
    pub fn is_empty(&self) -> bool {
        self.camera.is_none()
            && self.lens.is_none()
            && self.date_taken.is_none()
            && self.exposure.is_none()
            && self.aperture.is_none()
            && self.iso.is_none()
            && self.focal_length.is_none()
            && self.exposure_bias.is_none()
            && self.flash.is_none()
            && self.white_balance.is_none()
            && self.software.is_none()
            && self.artist.is_none()
            && self.copyright.is_none()
    }
}

/// Read common EXIF fields from a local image file. Returns an empty value
/// when the file has no readable EXIF block.
pub fn read(path: &Path) -> ExifInfo {
    let mut info = ExifInfo::default();
    let Ok(file) = std::fs::File::open(path) else {
        return info;
    };
    let mut reader = std::io::BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return info;
    };

    let make = text(&exif, exif::Tag::Make);
    let model = text(&exif, exif::Tag::Model);
    info.camera = combine_camera(make, model);
    info.lens = text(&exif, exif::Tag::LensModel).or_else(|| text(&exif, exif::Tag::LensMake));
    info.date_taken =
        display(&exif, exif::Tag::DateTimeOriginal).or_else(|| display(&exif, exif::Tag::DateTime));
    info.exposure = exposure_time(&exif);
    info.aperture = display(&exif, exif::Tag::FNumber);
    info.iso = display(&exif, exif::Tag::PhotographicSensitivity);
    let focal = display(&exif, exif::Tag::FocalLength);
    let focal_35 = display(&exif, exif::Tag::FocalLengthIn35mmFilm);
    info.focal_length = match (focal, focal_35) {
        (Some(focal), Some(focal_35)) if focal != focal_35 => {
            Some(format!("{focal} ({focal_35} equivalent)"))
        }
        (Some(focal), _) => Some(focal),
        (None, Some(focal_35)) => Some(format!("{focal_35} equivalent")),
        (None, None) => None,
    };
    info.exposure_bias = display(&exif, exif::Tag::ExposureBiasValue);
    info.flash = flash(&exif);
    info.white_balance = white_balance(&exif);
    info.software = text(&exif, exif::Tag::Software);
    info.artist = text(&exif, exif::Tag::Artist);
    info.copyright = text(&exif, exif::Tag::Copyright);
    info
}

fn combine_camera(make: Option<String>, model: Option<String>) -> Option<String> {
    match (make, model) {
        (Some(make), Some(model)) => {
            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (Some(make), None) => Some(make),
        (None, Some(model)) => Some(model),
        (None, None) => None,
    }
}

fn clean(value: String) -> Option<String> {
    let value = value
        .trim_matches('\0')
        .trim()
        .trim_matches('"')
        .trim()
        .to_string();
    (!value.is_empty()).then_some(value)
}

fn text(exif: &exif::Exif, tag: exif::Tag) -> Option<String> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    match &field.value {
        exif::Value::Ascii(values) => values
            .iter()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .find_map(clean),
        _ => clean(field.display_value().to_string()),
    }
}

fn display(exif: &exif::Exif, tag: exif::Tag) -> Option<String> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    clean(field.display_value().with_unit(exif).to_string())
}

fn exposure_time(exif: &exif::Exif) -> Option<String> {
    let field = exif.get_field(exif::Tag::ExposureTime, exif::In::PRIMARY)?;
    if let exif::Value::Rational(values) = &field.value
        && let Some(value) = values.first().map(|value| value.to_f64())
    {
        if value > 0.0 && value < 1.0 {
            let denominator = (1.0 / value).round();
            if denominator >= 1.0 {
                return Some(format!("1/{} s", denominator as u64));
            }
        }
        if value >= 1.0 {
            return Some(format!("{} s", format_number(value)));
        }
    }
    display(exif, exif::Tag::ExposureTime)
}

fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{}", value.round() as i64)
    } else {
        let text = format!("{value:.1}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn flash(exif: &exif::Exif) -> Option<String> {
    let field = exif.get_field(exif::Tag::Flash, exif::In::PRIMARY)?;
    if let exif::Value::Short(values) = &field.value
        && let Some(&value) = values.first()
    {
        let mut text = if value & 1 != 0 {
            "Fired".to_string()
        } else {
            "Did not fire".to_string()
        };
        match (value >> 3) & 3 {
            1 => text.push_str(", compulsory"),
            2 => text.push_str(", compulsory off"),
            3 => text.push_str(", auto"),
            _ => {}
        }
        return Some(text);
    }
    display(exif, exif::Tag::Flash)
}

fn white_balance(exif: &exif::Exif) -> Option<String> {
    let field = exif.get_field(exif::Tag::WhiteBalance, exif::In::PRIMARY)?;
    if let exif::Value::Short(values) = &field.value
        && let Some(&value) = values.first()
    {
        match value {
            0 => return Some("Auto".to_string()),
            1 => return Some("Manual".to_string()),
            _ => {}
        }
    }
    display(exif, exif::Tag::WhiteBalance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_name_does_not_repeat_the_make() {
        assert_eq!(
            combine_camera(Some("Google".into()), Some("Google Pixel 9".into())),
            Some("Google Pixel 9".into())
        );
        assert_eq!(
            combine_camera(Some("Canon".into()), Some("EOS R5".into())),
            Some("Canon EOS R5".into())
        );
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!(format_number(2.0), "2");
        assert_eq!(format_number(2.5), "2.5");
    }
}
