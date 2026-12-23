//! Минимальный IPP-принтер: ровно то, что нужно системе печати.
use crate::raster::{DPI, PAPER_MM};
use std::time::Instant;

const SIDE: i32 = 450; // боковое поле, сотые доли мм
const PAPER_LENGTHS: [i32; 6] = [100, 40, 60, 150, 200, 300]; // мм; первый по умолчанию
pub const PENDING: i32 = 3;
pub const HELD: i32 = 4;
pub const PRINTING: i32 = 5;
pub const CANCELED: i32 = 7;
pub const ABORTED: i32 = 8;
pub const COMPLETED: i32 = 9;

pub const INT: u8 = 0x21;
const BOOL: u8 = 0x22;
const ENUM: u8 = 0x23;
const RESOLUTION: u8 = 0x32;
const RANGE: u8 = 0x33;
const COLLECTION: u8 = 0x34;
const TEXT: u8 = 0x41;
const NAME: u8 = 0x42;
const KEYWORD: u8 = 0x44;
pub const URI: u8 = 0x45;
pub const CHARSET: u8 = 0x47;
pub const LANG: u8 = 0x48;
pub const MIME: u8 = 0x49;

pub enum Value {
    I(i32),
    S(String),
    Res(i32),
    Range(i32, i32),
    Coll(Vec<(&'static str, u8, Value)>),
}
use Value::{I, S};

fn s(v: &str) -> Value {
    S(v.into())
}

fn raw(tag: u8, value: &Value) -> Vec<u8> {
    match value {
        I(v) if tag == BOOL => vec![*v as u8],
        I(v) => v.to_be_bytes().to_vec(),
        S(v) => v.as_bytes().to_vec(),
        Value::Res(v) => [v.to_be_bytes().as_slice(), &v.to_be_bytes(), &[3]].concat(),
        Value::Range(a, b) => [a.to_be_bytes(), b.to_be_bytes()].concat(),
        Value::Coll(_) => Vec::new(),
    }
}

fn item(out: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    out.push(tag);
    out.extend((name.len() as u16).to_be_bytes());
    out.extend(name.as_bytes());
    out.extend((value.len() as u16).to_be_bytes());
    out.extend(value);
}

pub fn attr(out: &mut Vec<u8>, name: &str, tag: u8, values: &[Value]) {
    for (i, value) in values.iter().enumerate() {
        let key = if i == 0 { name } else { "" };
        item(out, tag, key, &raw(tag, value));
        if let Value::Coll(members) = value {
            for (member, mtag, mvalue) in members {
                item(out, 0x4A, "", member.as_bytes());
                if let Value::Coll(_) = mvalue {
                    attr(out, "", *mtag, std::slice::from_ref(mvalue));
                } else {
                    item(out, *mtag, "", &raw(*mtag, mvalue));
                }
            }
            item(out, 0x37, "", &[]);
        }
    }
}

fn media_name(mm: i32) -> Value {
    S(format!("custom_{PAPER_MM}x{mm}mm_{PAPER_MM}x{mm}mm"))
}

fn media_size(mm: i32) -> Value {
    Value::Coll(vec![
        ("x-dimension", INT, I(PAPER_MM as i32 * 100)),
        ("y-dimension", INT, I(mm * 100)),
    ])
}

fn media_col(mm: i32) -> Value {
    Value::Coll(vec![
        ("media-size", COLLECTION, media_size(mm)),
        ("media-size-name", KEYWORD, media_name(mm)),
        ("media-top-margin", INT, I(0)),
        ("media-bottom-margin", INT, I(0)),
        ("media-left-margin", INT, I(SIDE)),
        ("media-right-margin", INT, I(SIDE)),
        ("media-source", KEYWORD, s("main")),
        ("media-type", KEYWORD, s("stationery")),
    ])
}

struct Job {
    id: i32,
    state: i32,
    copies: i32,
    message: String,
    data: Vec<u8>,
}

/// Задание, переданное на печать.
pub struct Task {
    pub id: i32,
    pub copies: i32,
    pub data: Vec<u8>,
}

pub struct Service {
    uri: String,
    started: Instant,
    jobs: Vec<Job>,
    next_id: i32,
}

struct Request<'a> {
    attrs: Vec<(&'a [u8], &'a [u8])>,
    data: &'a [u8],
}

impl<'a> Request<'a> {
    fn parse(body: &'a [u8]) -> Option<Self> {
        let mut r = body.get(8..)?;
        let mut attrs: Vec<(&[u8], &[u8])> = Vec::new();
        let mut name: &[u8] = b"";
        fn field<'b>(r: &mut &'b [u8]) -> Option<&'b [u8]> {
            let n = usize::from(u16::from_be_bytes(r.get(..2)?.try_into().ok()?));
            let value = r.get(2..2 + n)?;
            *r = &r[2 + n..];
            Some(value)
        }
        loop {
            let (&tag, rest) = r.split_first()?;
            r = rest;
            match tag {
                3 => break,
                0..16 => continue,
                _ => {}
            }
            let new_name = field(&mut r)?;
            let value = field(&mut r)?;
            if !new_name.is_empty() {
                name = new_name;
            }
            if !attrs.iter().any(|a| a.0 == name) {
                attrs.push((name, value));
            }
        }
        Some(Request { attrs, data: r })
    }

    fn get(&self, key: &str) -> Option<&'a [u8]> {
        self.attrs.iter().find(|a| a.0 == key.as_bytes()).map(|a| a.1)
    }

    fn number(&self, key: &str) -> Option<i32> {
        self.get(key)?.try_into().ok().map(i32::from_be_bytes)
    }
}

impl Service {
    pub fn new(port: u16) -> Self {
        Service {
            uri: format!("ipp://127.0.0.1:{port}/ipp/print"),
            started: Instant::now(),
            jobs: Vec::new(),
            next_id: 1,
        }
    }

    /// Взять задание из очереди в печать. None, если его отменили.
    pub fn take(&mut self, id: i32) -> Option<Task> {
        let job = self.jobs.iter_mut().find(|j| j.id == id && j.state == PENDING)?;
        job.state = PRINTING;
        Some(Task { id, copies: job.copies, data: std::mem::take(&mut job.data) })
    }

    pub fn finish(&mut self, id: i32, result: Result<(), String>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            (job.state, job.message) = match result {
                Ok(()) => (COMPLETED, String::new()),
                Err(e) => (ABORTED, e),
            };
        }
    }

    fn printer_attributes(&self, out: &mut Vec<u8>) {
        out.push(4);
        let mut add = |name: &str, tag: u8, values: &[Value]| attr(out, name, tag, values);
        let printing = self.jobs.iter().any(|j| j.state == PRINTING);
        let queued = self.jobs.iter().filter(|j| j.state < CANCELED).count();
        let keywords = |list: &[&str]| list.iter().map(|v| s(v)).collect::<Vec<_>>();
        add("printer-uri-supported", URI, &[s(&self.uri)]);
        add("uri-security-supported", KEYWORD, &[s("none")]);
        add("uri-authentication-supported", KEYWORD, &[s("none")]);
        add("printer-name", NAME, &[s("MX10")]);
        add("printer-info", TEXT, &[s("MX10 thermal printer")]);
        add("printer-location", TEXT, &[s("USB desk")]);
        add("printer-make-and-model", TEXT, &[s("MX10 Thermal")]);
        add("printer-device-id", TEXT, &[s("MFG:MX;MDL:MX10;CMD:PWGRaster;")]);
        add("printer-uuid", URI, &[s("urn:uuid:6d783130-0000-4000-8000-000000000001")]);
        add("printer-more-info", URI, &[S(self.uri.replace("ipp:", "http:"))]);
        add("printer-state", ENUM, &[I(if printing { 4 } else { 3 })]);
        add("printer-state-reasons", KEYWORD, &[s("none")]);
        add("printer-is-accepting-jobs", BOOL, &[I(1)]);
        add("printer-up-time", INT, &[I(self.started.elapsed().as_secs() as i32 + 1)]);
        add("queued-job-count", INT, &[I(queued as i32)]);
        add("ipp-versions-supported", KEYWORD, &keywords(&["1.1", "2.0"]));
        add("ipp-features-supported", KEYWORD, &[s("ipp-everywhere")]);
        add("operations-supported", ENUM, &[2, 4, 5, 6, 8, 9, 10, 11].map(I));
        add("charset-configured", CHARSET, &[s("utf-8")]);
        add("charset-supported", CHARSET, &[s("utf-8")]);
        add("natural-language-configured", LANG, &[s("en")]);
        add("generated-natural-language-supported", LANG, &[s("en")]);
        add("document-format-default", MIME, &[s("image/pwg-raster")]);
        add("document-format-supported", MIME, &keywords(&["image/pwg-raster", "image/png", "image/jpeg"]));
        add("compression-supported", KEYWORD, &[s("none")]);
        add("pdl-override-supported", KEYWORD, &[s("attempted")]);
        add("multiple-document-jobs-supported", BOOL, &[I(0)]);
        add("multiple-operation-time-out", INT, &[I(60)]);
        add("job-creation-attributes-supported", KEYWORD, &keywords(&["copies", "media", "media-col"]));
        add("color-supported", BOOL, &[I(0)]);
        add("print-color-mode-default", KEYWORD, &[s("monochrome")]);
        add("print-color-mode-supported", KEYWORD, &[s("monochrome")]);
        add("copies-default", INT, &[I(1)]);
        add("copies-supported", RANGE, &[Value::Range(1, 20)]);
        add("sides-default", KEYWORD, &[s("one-sided")]);
        add("sides-supported", KEYWORD, &[s("one-sided")]);
        add("orientation-requested-default", ENUM, &[I(3)]);
        add("orientation-requested-supported", ENUM, &[I(3)]);
        add("output-bin-default", KEYWORD, &[s("face-down")]);
        add("output-bin-supported", KEYWORD, &[s("face-down")]);
        add("print-quality-default", ENUM, &[I(4)]);
        add("print-quality-supported", ENUM, &[I(4)]);
        let dpi = [Value::Res(DPI as i32)];
        add("printer-resolution-default", RESOLUTION, &dpi);
        add("printer-resolution-supported", RESOLUTION, &dpi);
        add("pwg-raster-document-resolution-supported", RESOLUTION, &dpi);
        add("pwg-raster-document-type-supported", KEYWORD, &[s("sgray_8")]);
        add("pwg-raster-document-sheet-back", KEYWORD, &[s("normal")]);
        add("media-default", KEYWORD, &[media_name(PAPER_LENGTHS[0])]);
        add("media-ready", KEYWORD, &[media_name(PAPER_LENGTHS[0])]);
        add("media-supported", KEYWORD, &PAPER_LENGTHS.map(media_name));
        add("media-col-default", COLLECTION, &[media_col(PAPER_LENGTHS[0])]);
        add("media-col-ready", COLLECTION, &[media_col(PAPER_LENGTHS[0])]);
        add("media-col-database", COLLECTION, &PAPER_LENGTHS.map(media_col));
        add("media-col-supported", KEYWORD, &keywords(&[
            "media-size", "media-size-name", "media-top-margin", "media-bottom-margin",
            "media-left-margin", "media-right-margin", "media-source", "media-type",
        ]));
        add("media-size-supported", COLLECTION, &PAPER_LENGTHS.map(media_size));
        add("media-source-supported", KEYWORD, &[s("main")]);
        add("media-type-supported", KEYWORD, &[s("stationery")]);
        add("media-top-margin-supported", INT, &[I(0)]);
        add("media-bottom-margin-supported", INT, &[I(0)]);
        add("media-left-margin-supported", INT, &[I(SIDE)]);
        add("media-right-margin-supported", INT, &[I(SIDE)]);
    }

    fn job_attributes(&self, job: &Job, out: &mut Vec<u8>) {
        let reason = match job.state {
            HELD => "job-incoming",
            PRINTING => "job-printing",
            CANCELED => "job-canceled-by-user",
            ABORTED => "aborted-by-system",
            COMPLETED => "job-completed-successfully",
            _ => "none",
        };
        let message: String = job.message.chars().take(100).collect();
        out.push(2);
        attr(out, "job-id", INT, &[I(job.id)]);
        attr(out, "job-uri", URI, &[S(format!("{}/{}", self.uri, job.id))]);
        attr(out, "job-printer-uri", URI, &[s(&self.uri)]);
        attr(out, "job-name", NAME, &[s("job")]);
        attr(out, "job-state", ENUM, &[I(job.state)]);
        attr(out, "job-state-reasons", KEYWORD, &[s(reason)]);
        attr(out, "job-state-message", TEXT, &[S(message)]);
    }

    /// Запрос IPP -> ответ и номер задания, готового к печати.
    pub fn handle(&mut self, body: &[u8]) -> Option<(Vec<u8>, Option<i32>)> {
        let request = Request::parse(body)?;
        let op = u16::from_be_bytes([body[2], body[3]]);
        let reply = |status: u16, groups: &[u8]| {
            let mut out = body[..2].to_vec();
            out.extend(status.to_be_bytes());
            out.extend(&body[4..8]);
            out.push(1);
            attr(&mut out, "attributes-charset", CHARSET, &[s("utf-8")]);
            attr(&mut out, "attributes-natural-language", LANG, &[s("en")]);
            out.extend(groups);
            out.push(3);
            out
        };
        crate::log::debug(format!("IPP операция {op:#06x}, {} байт данных", request.data.len()));
        let mut groups = Vec::new();
        let id = request.number("job-id").or_else(|| {
            let uri = std::str::from_utf8(request.get("job-uri")?).ok()?;
            uri.rsplit('/').next()?.parse().ok()
        });
        let index = self.jobs.iter().position(|j| Some(j.id) == id);
        let mut ready = None;
        let status = match op {
            0x000B => {
                self.printer_attributes(&mut groups);
                0
            }
            0x0004 => 0, // Validate-Job
            0x0002 | 0x0005 => {
                // Print-Job, Create-Job
                if op == 0x0002 && request.data.is_empty() {
                    0x0400
                } else {
                    let mut job = Job {
                        id: self.next_id,
                        state: HELD,
                        copies: request.number("copies").unwrap_or(1).clamp(1, 20),
                        message: String::new(),
                        data: Vec::new(),
                    };
                    self.next_id += 1;
                    if op == 0x0002 {
                        (job.state, job.data) = (PENDING, request.data.to_vec());
                        ready = Some(job.id);
                    }
                    // Короткая история: лишнее забываем, начиная со старых.
                    while self.jobs.len() >= 50 {
                        let Some(old) = self.jobs.iter().position(|j| j.state >= CANCELED) else { break };
                        self.jobs.remove(old);
                    }
                    self.job_attributes(&job, &mut groups);
                    self.jobs.push(job);
                    0
                }
            }
            0x000A => {
                // Get-Jobs
                let done = request.get("which-jobs") == Some(b"completed");
                for job in self.jobs.iter().filter(|j| (j.state >= CANCELED) == done) {
                    self.job_attributes(job, &mut groups);
                }
                0
            }
            0x0006 | 0x0008 | 0x0009 => match index {
                None => 0x0406,
                Some(i) => {
                    let job = &mut self.jobs[i];
                    let allowed = match op {
                        0x0006 => job.state == HELD, // Send-Document
                        0x0008 => matches!(job.state, PENDING | HELD), // Cancel-Job
                        _ => true,
                    };
                    if !allowed {
                        0x0404
                    } else {
                        if op == 0x0006 && !request.data.is_empty() {
                            (job.state, job.data) = (PENDING, request.data.to_vec());
                            ready = Some(job.id);
                        } else if op == 0x0006 {
                            job.state = COMPLETED;
                        } else if op == 0x0008 {
                            (job.state, job.data) = (CANCELED, Vec::new());
                        }
                        self.job_attributes(&self.jobs[i], &mut groups);
                        0
                    }
                }
            },
            _ => 0x0501,
        };
        Some((reply(status, &groups), ready))
    }
}
