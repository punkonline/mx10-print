//! HTTP-часть IPP: сервер и отправка задания уже запущенному серверу.
use crate::ble::{Ble, Link};
use crate::ipp::{self, Service, Task};
use crate::log::say;
use crate::settings::Settings;
use crate::{printer, raster};
use image::GrayImage;
use std::io::{Cursor, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_BODY: u64 = 64 * 1024 * 1024; // максимальный размер задания

fn print(cfg: &Settings, link: Option<&Link>, task: &Task, stop: &AtomicBool) -> Result<(), String> {
    let dither = !cfg.no_dither;
    let mut pages = Vec::new();
    let mut add = |page: GrayImage| {
        pages.extend(raster::fit(&page, dither)?);
        // Защита памяти: не больше примерно 20 метров ленты за раз.
        let rows: u64 = pages.iter().map(|p| u64::from(p.height())).sum();
        if rows > 160_000 { Err("слишком длинное задание".into()) } else { Ok(()) }
    };
    if task.data.starts_with(b"RaS2") {
        raster::parse_pwg(&task.data, add)?;
    } else {
        add(raster::from_memory(&task.data)?)?;
    }
    say(format!(
        "задание {}: страниц {}, порядок {}",
        task.id,
        pages.len(),
        if cfg.reverse_pages { "обратный" } else { "как прислан" }
    ));
    if cfg.reverse_pages {
        pages.reverse();
    }
    for page in &pages {
        for _ in 0..task.copies {
            if stop.load(Ordering::SeqCst) {
                return Err("принтер остановлен".into());
            }
            printer::output(cfg, link, page)?;
        }
    }
    Ok(())
}

fn answer(mut request: tiny_http::Request, service: &Mutex<Service>, queue: &Sender<i32>) {
    // Только настоящий IPP: веб-страница из браузера такой запрос не отправит.
    let ipp = request.headers().iter().any(|h| {
        h.field.equiv("Content-Type")
            && h.value.as_str().split(';').next() == Some("application/ipp")
    });
    if *request.method() != tiny_http::Method::Post || !ipp {
        let _ = request.respond(tiny_http::Response::empty(415));
        return;
    }
    let mut body = Vec::new();
    let read = request.as_reader().take(MAX_BODY + 1).read_to_end(&mut body);
    if read.is_err() || body.len() as u64 > MAX_BODY {
        let _ = request.respond(tiny_http::Response::empty(413));
        return;
    }
    let result = service.lock().unwrap().handle(&body);
    let Some((reply, ready)) = result else {
        let _ = request.respond(tiny_http::Response::empty(400));
        return;
    };
    if let Some(id) = ready {
        let _ = queue.send(id);
    }
    let header = tiny_http::Header::from_bytes("Content-Type", "application/ipp").unwrap();
    let _ = request.respond(tiny_http::Response::from_data(reply).with_header(header));
}

pub struct Server {
    http: Option<Arc<tiny_http::Server>>,
    port: u16,
    listener: Option<JoinHandle<()>>,
    worker: Option<JoinHandle<()>>,
    link: Option<Arc<Link>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    pub fn start(cfg: &Settings) -> Result<Server, String> {
        let http = tiny_http::Server::http((Ipv4Addr::LOCALHOST, cfg.port))
            .map_err(|e| format!("Порт {} занят: {e}", cfg.port))?;
        let http = Arc::new(http);
        // Подключаемся только после того, как порт точно наш.
        let link = match cfg.fake {
            true => None,
            false => Some(Arc::new(Link::open(Ble::new(&cfg.address))?)),
        };
        let service = Arc::new(Mutex::new(Service::new(cfg.port)));
        let stop = Arc::new(AtomicBool::new(false));
        let (queue, jobs) = channel::<i32>();

        let worker = {
            let (cfg, link) = (cfg.clone(), link.clone());
            let (service, stop) = (service.clone(), stop.clone());
            std::thread::spawn(move || {
                while let Ok(id) = jobs.recv() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some(task) = service.lock().unwrap().take(id) else { continue };
                    // Ошибка в одном задании не должна ронять весь принтер.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        print(&cfg, link.as_deref(), &task, &stop)
                    }))
                    .unwrap_or_else(|_| Err("внутренняя ошибка".into()));
                    if let Err(e) = &result {
                        say(format!("задание {id}: {e}"));
                    }
                    service.lock().unwrap().finish(task.id, result);
                }
            })
        };
        let listener = {
            let http = http.clone();
            std::thread::spawn(move || {
                for request in http.incoming_requests() {
                    let (service, queue) = (service.clone(), queue.clone());
                    std::thread::spawn(move || answer(request, &service, &queue));
                }
            })
        };
        say(format!("принтер доступен: ipp://127.0.0.1:{}/ipp/print", cfg.port));
        Ok(Server { http: Some(http), port: cfg.port, listener: Some(listener), worker: Some(worker), link, stop })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(http) = &self.http {
            http.unblock();
        }
        if let Some(t) = self.listener.take() {
            let _ = t.join();
        }
        if let Some(link) = self.link.take() {
            link.close();
        }
        // tiny_http закрывает порт в своём потоке: дожидаемся, чтобы сразу можно было запустить снова.
        self.http.take();
        for _ in 0..100 {
            if std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, self.port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Поток печати сам завершится, когда освободится очередь.
        self.worker.take();
    }
}

/// Отдаёт страницу запущенному серверу. false, если он не запущен.
pub fn send(port: u16, img: &GrayImage) -> Result<bool, String> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(2)) else {
        return Ok(false);
    };
    let mut body = vec![2, 0, 0, 2, 0, 0, 0, 1, 1];
    let text = |v: &str| ipp::Value::S(v.into());
    ipp::attr(&mut body, "attributes-charset", ipp::CHARSET, &[text("utf-8")]);
    ipp::attr(&mut body, "attributes-natural-language", ipp::LANG, &[text("en")]);
    let uri = format!("ipp://127.0.0.1:{port}/ipp/print");
    ipp::attr(&mut body, "printer-uri", ipp::URI, &[ipp::Value::S(uri)]);
    ipp::attr(&mut body, "document-format", ipp::MIME, &[text("image/png")]);
    body.push(3);
    let mut png = Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    body.extend(png.into_inner());

    let head = format!(
        "POST /ipp/print HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/ipp\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut reply = Vec::new();
    let io = stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .and_then(|()| stream.write_all(head.as_bytes()))
        .and_then(|()| stream.write_all(&body))
        .and_then(|()| stream.read_to_end(&mut reply));
    let start = reply.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
    let accepted = reply.starts_with(b"HTTP/1.1 200")
        && start.and_then(|i| reply.get(i + 2..i + 4)) == Some(&[0, 0]);
    match (accepted, io) {
        (true, _) => Ok(true),
        (false, Err(e)) => Err(format!("Принтер не ответил: {e}")),
        (false, Ok(_)) => Err("Принтер отклонил задание".into()),
    }
}
