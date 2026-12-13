use crate::{Current, Day, Hour, Units};

pub fn temp(c: f32, u: Units) -> f32 {
    match u {
        Units::Us => c * 9.0 / 5.0 + 32.0,
        Units::Metric | Units::Uk => c,
    }
}

pub fn speed(kmh: f32, u: Units) -> f32 {
    match u {
        Units::Metric => kmh,
        Units::Uk | Units::Us => kmh / 1.609_344,
    }
}

pub fn rain(mm: f32, u: Units) -> f32 {
    match u {
        Units::Us => mm / 25.4,
        Units::Metric | Units::Uk => mm,
    }
}

pub fn current(c: &Current, u: Units) -> Current {
    Current { temp: temp(c.temp, u), feels: temp(c.feels, u), wind: speed(c.wind, u), gust: speed(c.gust, u), precip_mm: rain(c.precip_mm, u), ..c.clone() }
}

pub fn hour(h: &Hour, u: Units) -> Hour {
    Hour { temp: temp(h.temp, u), precip_mm: rain(h.precip_mm, u), ..h.clone() }
}

pub fn day(d: &Day, u: Units) -> Day {
    Day { min: temp(d.min, u), max: temp(d.max, u), precip_mm: rain(d.precip_mm, u), ..d.clone() }
}

pub fn name(u: Units) -> &'static str {
    match u {
        Units::Metric => "metric",
        Units::Uk => "uk",
        Units::Us => "us",
    }
}

pub fn from_name(s: &str) -> Option<Units> {
    match s {
        "metric" => Some(Units::Metric),
        "uk" => Some(Units::Uk),
        "us" => Some(Units::Us),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Condition;

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn conversions() {
        assert!(near(temp(100.0, Units::Us), 212.0));
        assert!(near(temp(-40.0, Units::Us), -40.0));
        assert!(near(temp(21.5, Units::Uk), 21.5));
        assert!(near(speed(16.09344, Units::Uk), 10.0));
        assert!(near(speed(16.09344, Units::Us), 10.0));
        assert!(near(speed(20.0, Units::Metric), 20.0));
        assert!(near(rain(25.4, Units::Us), 1.0));
        assert!(near(rain(3.0, Units::Uk), 3.0));
        let c = Current {
            temp: 10.0,
            feels: 8.0,
            condition: Condition::Rain,
            is_day: true,
            wind: 32.18688,
            gust: 50.0,
            wind_dir_deg: 270,
            humidity_pct: 80,
            pressure_hpa: 1013.0,
            uv: 1.0,
            precip_mm: 2.54,
        };
        let us = current(&c, Units::Us);
        assert!(near(us.temp, 50.0) && near(us.wind, 20.0) && near(us.precip_mm, 0.1) && near(us.pressure_hpa, 1013.0));
        let uk = current(&c, Units::Uk);
        assert!(near(uk.temp, 10.0) && near(uk.wind, 20.0) && near(uk.precip_mm, 2.54));
    }
}
