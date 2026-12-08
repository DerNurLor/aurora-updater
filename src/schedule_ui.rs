use crate::design as d;
use chrono::{NaiveTime, Timelike};
use eframe::egui::{self, RichText, Ui};

fn parse(value: &str) -> Vec<(u32, u32)> {
    let mut result: Vec<_> = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|s| {
            NaiveTime::parse_from_str(s, "%H:%M")
                .ok()
                .map(|t| (t.hour(), t.minute()))
        })
        .collect();

    result.sort_unstable();
    result.dedup();

    result
}

fn serialize(times: &[(u32, u32)]) -> String {
    let mut sorted = times.to_vec();

    sorted.sort_unstable();
    sorted.dedup();

    sorted
        .iter()
        .map(|(h, m)| format!("{h:02}:{m:02}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn next_time(times: &[(u32, u32)]) -> Option<(u32, u32)> {
    (0..24)
        .flat_map(|h| (0..60).map(move |m| (h, m)))
        .find(|t| !times.contains(t))
}

pub fn show(ui: &mut Ui, value: &mut String) {
    let mut times = parse(value);
    let mut changed = false;

    if times.is_empty() {
        times.push((3, 0));
        changed = true;
    }

    ui.label(RichText::new("Daily update times").strong());

    d::caption(ui, "Local time · 24-hour format");

    let mut remove = None;
    let count = times.len();

    for (index, time) in times.iter_mut().enumerate() {
        ui.push_id(("schedule-picker", index), |ui| {
            ui.horizontal_wrapped(|ui| {
                d::icon(ui, d::Icon::Clock, d::palette(ui).muted);

                d::caption(ui, format!("Schedule {}", index + 1));

                let old = *time;

                egui::ComboBox::from_id_salt("hour")
                    .width(55.0)
                    .selected_text(format!("{:02}", time.0))
                    .show_ui(ui, |ui| {
                        for hour in 0..24u32 {
                            ui.selectable_value(&mut time.0, hour, format!("{hour:02}"));
                        }
                    });

                ui.label(":");

                egui::ComboBox::from_id_salt("minute")
                    .width(55.0)
                    .selected_text(format!("{:02}", time.1))
                    .show_ui(ui, |ui| {
                        for minute in 0..60u32 {
                            ui.selectable_value(&mut time.1, minute, format!("{minute:02}"));
                        }
                    });

                changed |= old != *time;

                if d::action(ui, "Remove", false, count > 1).clicked() {
                    remove = Some(index);
                }
            });
        });

        d::divider(ui);
    }

    if let Some(index) = remove {
        times.remove(index);
        changed = true;
    }

    ui.horizontal_wrapped(|ui| {
        if d::action(ui, "+ Add time", false, times.len() < 24).clicked() {
            if let Some(time) = next_time(&times) {
                times.push(time);
                changed = true;
            }
        }

        for (label, time) in [("Morning", (6, 0)), ("Evening", (21, 0)), ("Night", (3, 0))] {
            if d::action(ui, label, false, times.len() < 24 && !times.contains(&time)).clicked() {
                times.push(time);
                changed = true;
            }
        }
    });

    if changed {
        *value = serialize(&times);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_normalize() {
        assert_eq!(parse("19:30, 03:00, 03:00"), vec![(3, 0), (19, 30)],);

        assert_eq!(serialize(&[(19, 30), (3, 0)]), "03:00, 19:30",);
    }

    #[test]
    fn invalid_times() {
        assert!(parse("25:10, 12:99").is_empty());
    }
}
