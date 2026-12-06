//! Pure protocol and charging-case import rules for DJI Mic Mini 2S.

pub mod align;
pub mod duml;
pub mod import;

fn valid_date(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> bool {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}
