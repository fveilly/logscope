//! Rendu des enregistrements en octets et localisation des preuves.

use crate::model::{Body, Evidence, Record};

/// Contexte temporel du rendu.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    /// Date `MM-DD` affichée par logcat (sans année, comme le vrai format).
    pub month: u32,
    pub day: u32,
    pub year: u32,
    /// Heure de début de l'incident, en millisecondes depuis minuit.
    pub start_ms_of_day: u64,
}

impl Clock {
    fn hms(&self, t_ms: u64) -> (u64, u64, u64, u64) {
        let ms = self.start_ms_of_day + t_ms;
        let (s, ms) = (ms / 1000, ms % 1000);
        let (m, s) = (s / 60, s % 60);
        let (h, m) = (m / 60, m % 60);
        (h % 24, m, s, ms)
    }

    pub fn logcat_time(&self, t_ms: u64) -> String {
        let (h, m, s, ms) = self.hms(t_ms);
        format!(
            "{:02}-{:02} {h:02}:{m:02}:{s:02}.{ms:03}",
            self.month, self.day
        )
    }

    pub fn iso_time(&self, t_ms: u64) -> String {
        let (h, m, s, ms) = self.hms(t_ms);
        format!(
            "{:04}-{:02}-{:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z",
            self.year, self.month, self.day
        )
    }
}

/// Fusionne bruit et événements injectés par ordre de temps. À temps égal, l'ordre
/// d'origine est conservé (tri stable), le bruit passant avant les injections.
pub fn merge(mut noise: Vec<Record>, mut injected: Vec<Record>) -> Vec<Record> {
    noise.append(&mut injected);
    noise.sort_by_key(|r| r.t_ms);
    noise
}

fn render_line(clock: &Clock, record: &Record) -> String {
    match &record.body {
        Body::Logcat {
            pid,
            tid,
            level,
            tag,
            msg,
        } => format!(
            "{} {pid:5} {tid:5} {level} {tag:<8}: {msg}",
            clock.logcat_time(record.t_ms)
        ),
        Body::Json(value) => {
            let mut object = value.clone();
            if let Some(map) = object.as_object_mut() {
                map.insert(
                    "ts".to_owned(),
                    serde_json::Value::String(clock.iso_time(record.t_ms)),
                );
            }
            object.to_string()
        }
        Body::Raw(text) => text.clone(),
    }
}

/// Rend les enregistrements (fins de ligne `\n`) et retourne les preuves localisées.
pub fn render(clock: &Clock, records: &[Record]) -> (Vec<u8>, Vec<Evidence>) {
    let mut out = Vec::with_capacity(records.len() * 120);
    let mut evidence = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let line = render_line(clock, record);
        if let Some((role, summary)) = &record.annotation {
            evidence.push(Evidence {
                line: index as u64 + 1,
                byte_offset: out.len() as u64,
                byte_len: line.len() as u64,
                component: record.component(),
                role: *role,
                summary: summary.clone(),
            });
        }
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    }
    (out, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;

    #[test]
    fn threadtime_layout_matches_logcat() {
        let clock = Clock {
            month: 11,
            day: 20,
            year: 2026,
            start_ms_of_day: 10 * 3_600_000 + 42 * 60_000 + 15_220,
        };
        let record = Record {
            t_ms: 0,
            body: Body::Logcat {
                pid: 2104,
                tid: 2131,
                level: 'W',
                tag: "MediaDrmBridge".to_owned(),
                msg: "Waiting for key".to_owned(),
            },
            annotation: Some((Role::Essential, "x".to_owned())),
        };
        let (bytes, evidence) = render(&clock, &[record]);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "11-20 10:42:15.220  2104  2131 W MediaDrmBridge: Waiting for key\n"
        );
        assert_eq!(evidence[0].line, 1);
        assert_eq!(evidence[0].byte_offset, 0);
    }

    #[test]
    fn short_tags_are_padded_to_eight() {
        let clock = Clock {
            month: 1,
            day: 2,
            year: 2026,
            start_ms_of_day: 0,
        };
        let record = Record::noise(
            1,
            Body::Logcat {
                pid: 1,
                tid: 2,
                level: 'I',
                tag: "ORB".to_owned(),
                msg: "m".to_owned(),
            },
        );
        let (bytes, _) = render(&clock, &[record]);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "01-02 00:00:00.001     1     2 I ORB     : m\n"
        );
    }
}
