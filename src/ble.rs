//! Связь с принтером по Bluetooth LE.
use crate::log::{debug, say};
use crate::protocol::{FLOW_PAUSE, FLOW_RESUME, command};
use btleplug::api::{
    Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use std::sync::Mutex;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, sleep, timeout};

const TX_UUID: &str = "0000ae01-0000-1000-8000-00805f9b34fb";
const RX_UUID: &str = "0000ae02-0000-1000-8000-00805f9b34fb";
const RETRY: u32 = 5; // пауза перед повторным подключением, с
const KEEPALIVE: u32 = 10; // как часто проверять связь в простое, с

/// То, что нужно от принтера. Отдельно от Bluetooth, чтобы проверять без него.
#[allow(async_fn_in_trait)]
pub trait Transport {
    /// Подключиться, если ещё не подключены.
    async fn connect(&mut self) -> Result<(), String>;
    async fn disconnect(&mut self);
    async fn connected(&self) -> bool;
    fn chunk(&self) -> usize;
    async fn write(&mut self, data: &[u8]) -> Result<(), String>;
    /// Следующее уведомление принтера, если уже пришло.
    fn reply(&mut self) -> Option<Vec<u8>>;
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn limit<T>(
    seconds: u64,
    work: impl Future<Output = btleplug::Result<T>>,
) -> Result<T, String> {
    timeout(Duration::from_secs(seconds), work)
        .await
        .map_err(|_| "принтер не отвечает")?
        .map_err(text)
}

async fn adapter() -> Result<Adapter, String> {
    let manager = Manager::new().await.map_err(text)?;
    let adapters = manager.adapters().await.map_err(text)?;
    adapters.into_iter().next().ok_or_else(|| "адаптер Bluetooth не найден".into())
}

/// Имя и адрес всех видимых устройств.
async fn discover(
    adapter: &Adapter,
) -> Result<Vec<(Peripheral, String, String)>, String> {
    let mut found = Vec::new();
    for p in adapter.peripherals().await.map_err(text)? {
        let name = p.properties().await.ok().flatten().and_then(|x| x.local_name);
        let address = p.address().to_string();
        found.push((p, name.unwrap_or_default(), address));
    }
    Ok(found)
}

pub fn scan() -> Result<(), String> {
    runtime()?.block_on(async {
        let adapter = adapter().await?;
        adapter.start_scan(ScanFilter::default()).await.map_err(text)?;
        sleep(Duration::from_secs(8)).await;
        let found = discover(&adapter).await;
        let _ = adapter.stop_scan().await;
        let mut count = 0;
        for (_, name, address) in found?.iter().filter(|x| !x.1.is_empty()) {
            say(format!("{address}  {name}"));
            count += 1;
        }
        say(format!("Найдено устройств: {count}"));
        Ok(())
    })
}

struct Connection {
    peripheral: Peripheral,
    tx: Option<Characteristic>,
}

pub struct Ble {
    address: String,
    adapter: Option<Adapter>,
    link: Option<Connection>,
    chunk: usize,
    sender: UnboundedSender<Vec<u8>>,
    replies: UnboundedReceiver<Vec<u8>>,
}

impl Ble {
    pub fn new(address: &str) -> Self {
        let (sender, replies) = unbounded_channel();
        Ble { address: address.trim().into(), adapter: None, link: None, chunk: 20, sender, replies }
    }

    async fn find(&mut self) -> Result<Peripheral, String> {
        if self.adapter.is_none() {
            self.adapter = Some(adapter().await?);
        }
        let adapter = self.adapter.as_ref().unwrap();
        adapter.start_scan(ScanFilter::default()).await.map_err(text)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut result = Err("принтер не найден: включите его и отключите от телефона".into());
        while Instant::now() < deadline {
            sleep(Duration::from_millis(250)).await;
            let wanted = discover(adapter).await?.into_iter().find(|(p, name, address)| {
                if self.address.is_empty() {
                    name.starts_with("MX10")
                } else {
                    address.eq_ignore_ascii_case(&self.address)
                        || p.id().to_string().eq_ignore_ascii_case(&self.address)
                }
            });
            if let Some((p, _, _)) = wanted {
                result = Ok(p);
                break;
            }
        }
        let _ = adapter.stop_scan().await;
        result
    }

    async fn setup(&mut self) -> Result<(), String> {
        let peripheral = self.find().await?;
        // Запоминаем сразу, чтобы отключить и при прерванном подключении.
        self.link = Some(Connection { peripheral: peripheral.clone(), tx: None });
        limit(15, peripheral.connect()).await?;
        limit(15, peripheral.discover_services()).await?;
        let chars = peripheral.characteristics();
        let get = |uuid: &str| {
            chars
                .iter()
                .find(|c| c.uuid.to_string() == uuid)
                .cloned()
                .ok_or("это не принтер MX10: нет нужной характеристики")
        };
        let (tx, rx) = (get(TX_UUID)?, get(RX_UUID)?);
        if !tx.properties.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE) {
            debug("принтер не объявил запись без ответа, пробуем всё равно");
        }
        let mut stream = limit(10, peripheral.notifications()).await?;
        limit(10, peripheral.subscribe(&rx)).await?;
        let sender = self.sender.clone();
        tokio::spawn(async move {
            while let Some(n) = stream.next().await {
                if n.uuid == rx.uuid && sender.send(n.value).is_err() {
                    break;
                }
            }
        });
        self.chunk = usize::from(peripheral.mtu()).saturating_sub(3).clamp(20, 200);
        self.link = Some(Connection { peripheral, tx: Some(tx) });
        Ok(())
    }
}

impl Transport for Ble {
    async fn connect(&mut self) -> Result<(), String> {
        if self.connected().await {
            return Ok(());
        }
        self.disconnect().await;
        if let Err(e) = self.setup().await {
            self.disconnect().await;
            self.adapter = None; // адаптер могли выключить
            return Err(e);
        }
        say("принтер подключён");
        Ok(())
    }

    async fn disconnect(&mut self) {
        if let Some(link) = self.link.take()
            && let Err(e) = limit(5, link.peripheral.disconnect()).await
        {
            debug(format!("отключение: {e}"));
        }
    }

    async fn connected(&self) -> bool {
        match &self.link {
            Some(Connection { peripheral, tx: Some(_) }) => {
                peripheral.is_connected().await.unwrap_or(false)
            }
            _ => false,
        }
    }

    fn chunk(&self) -> usize {
        self.chunk
    }

    async fn write(&mut self, data: &[u8]) -> Result<(), String> {
        let Some(Connection { peripheral, tx: Some(tx) }) = &self.link else {
            return Err("нет соединения с принтером".into());
        };
        limit(10, peripheral.write(tx, data, WriteType::WithoutResponse)).await
    }

    fn reply(&mut self) -> Option<Vec<u8>> {
        let packet = self.replies.try_recv().ok()?;
        debug(format!("от принтера: {packet:02x?}"));
        Some(packet)
    }
}

/// Отправляет одно задание.
async fn send<T: Transport>(t: &mut T, data: &[u8]) -> Result<(), String> {
    // Пока не отправлено ни одного пакета, повторять безопасно.
    let mut attempt = 1;
    let mut sent = loop {
        let first = async {
            t.connect().await?;
            while t.reply().is_some() {}
            let size = t.chunk().min(data.len());
            t.write(&data[..size]).await.map(|()| size)
        };
        match first.await {
            Ok(size) => break size,
            Err(e) => {
                t.disconnect().await;
                if attempt == 3 {
                    return Err(e);
                }
                say(format!("попытка {attempt} не удалась: {e}"));
                attempt += 1;
                sleep(Duration::from_secs(2)).await;
            }
        }
    };
    // Дальше без повторов, иначе чек напечатается дважды.
    let size = t.chunk();
    let mut paused = false;
    while sent < data.len() {
        sleep(Duration::from_millis(20)).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            while let Some(packet) = t.reply() {
                if packet == FLOW_PAUSE {
                    paused = true;
                } else if packet == FLOW_RESUME {
                    paused = false;
                }
            }
            if !t.connected().await {
                return Err("связь оборвалась во время печати".into());
            }
            if !paused {
                break;
            }
            if Instant::now() > deadline {
                return Err("принтер приостановил приём и не продолжил".into());
            }
            sleep(Duration::from_millis(20)).await;
        }
        let end = (sent + size).min(data.len());
        t.write(&data[sent..end]).await?;
        sent = end;
    }
    // Ответ на запрос состояния в конце задания означает, что всё принято.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut answered = false;
    while !answered && Instant::now() < deadline && t.connected().await {
        sleep(Duration::from_millis(50)).await;
        while let Some(packet) = t.reply() {
            answered |= packet.get(2) == Some(&0xa3);
        }
    }
    if !answered {
        say("принтер не подтвердил окончание печати");
    }
    sleep(Duration::from_secs(2)).await;
    Ok(())
}

struct Job {
    data: Vec<u8>,
    reply: SyncSender<Result<(), String>>,
}

/// Держит соединение: подключает, проверяет, переподключает и печатает.
async fn keep<T: Transport>(t: &mut T, jobs: &mut UnboundedReceiver<Job>) {
    let mut last_error = String::new();
    let mut wait = 0; // секунд до следующей проверки
    let mut was_connected = false;
    loop {
        let connected = t.connected().await;
        if was_connected && !connected {
            say("соединение с принтером потеряно");
            wait = 0;
        }
        was_connected = connected;
        if wait == 0 {
            let ping = async {
                t.connect().await?;
                while t.reply().is_some() {}
                // Запрос состояния: проверка связи, ничего не печатает.
                t.write(&command(0xA3, &[0])).await
            };
            match ping.await {
                Ok(()) => {
                    last_error.clear();
                    was_connected = true;
                    wait = KEEPALIVE;
                }
                Err(e) => {
                    if e != last_error {
                        say(format!("нет связи: {e}. Пробую снова"));
                        last_error = e;
                    }
                    t.disconnect().await;
                    wait = RETRY;
                }
            }
        }
        match timeout(Duration::from_secs(1), jobs.recv()).await {
            Ok(Some(job)) => {
                let result = send(t, &job.data).await;
                was_connected = t.connected().await;
                let _ = job.reply.send(result);
            }
            Ok(None) => return,
            Err(_) => wait = wait.saturating_sub(1),
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(text)
}

/// Постоянное соединение в отдельном потоке, пока не вызван `close`.
pub struct Link {
    jobs: Mutex<Option<UnboundedSender<Job>>>,
    stop: tokio::sync::watch::Sender<bool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Link {
    pub fn open<T: Transport + Send + 'static>(mut t: T) -> Result<Link, String> {
        let (jobs, mut queue) = unbounded_channel();
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let runtime = runtime()?;
        let thread = std::thread::spawn(move || {
            runtime.block_on(async {
                tokio::select! {
                    _ = stopped.wait_for(|s| *s) => {}
                    () = keep(&mut t, &mut queue) => {}
                }
                if t.connected().await {
                    say("принтер отключён");
                }
                t.disconnect().await;
            });
        });
        Ok(Link { jobs: Mutex::new(Some(jobs)), stop, thread: Mutex::new(Some(thread)) })
    }

    pub fn print(&self, data: Vec<u8>) -> Result<(), String> {
        let (reply, result) = sync_channel(1);
        let sent = self.jobs.lock().unwrap().as_ref().is_some_and(|j| j.send(Job { data, reply }).is_ok());
        if !sent {
            return Err("принтер остановлен".into());
        }
        result.recv().unwrap_or_else(|_| Err("принтер остановлен".into()))
    }

    pub fn close(&self) {
        let _ = self.stop.send(true);
        self.jobs.lock().unwrap().take();
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}

/// Разовая печать: подключиться, напечатать, отключиться.
pub fn print_once<T: Transport>(mut t: T, data: &[u8]) -> Result<(), String> {
    runtime()?.block_on(async {
        let result = send(&mut t, data).await;
        t.disconnect().await;
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    /// Имитация принтера: журнал событий и переключатели «выключен» и «обрыв».
    #[derive(Clone, Default)]
    struct Fake {
        events: Arc<Mutex<Vec<&'static str>>>,
        off: Arc<AtomicBool>,
        up: Arc<AtomicBool>,
        replies: Vec<Vec<u8>>,
        fail_write: bool,
    }

    impl Fake {
        fn event(&self, e: &'static str) {
            let mut events = self.events.lock().unwrap();
            if events.last() != Some(&e) {
                events.push(e);
            }
        }
        fn take(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.events.lock().unwrap())
        }
    }

    impl Transport for Fake {
        async fn connect(&mut self) -> Result<(), String> {
            if self.off.load(SeqCst) {
                self.event("notfound");
                return Err("выключен".into());
            }
            if !self.up.swap(true, SeqCst) {
                self.event("connect");
            }
            Ok(())
        }
        async fn disconnect(&mut self) {
            if self.up.swap(false, SeqCst) {
                self.event("disconnect");
            }
        }
        async fn connected(&self) -> bool {
            self.up.load(SeqCst)
        }
        fn chunk(&self) -> usize {
            100
        }
        async fn write(&mut self, data: &[u8]) -> Result<(), String> {
            if std::mem::take(&mut self.fail_write) {
                return Err("устаревшее соединение".into());
            }
            self.event(if data.len() == 9 { "ping" } else { "data" });
            if data.ends_with(&command(0xA3, &[0])) && data.len() != 9 {
                self.replies.push(vec![0x51, 0x78, 0xa3]);
            }
            Ok(())
        }
        fn reply(&mut self) -> Option<Vec<u8>> {
            self.replies.pop()
        }
    }

    fn job() -> Vec<u8> {
        let mut data = vec![0; 450];
        data.extend(command(0xA3, &[0]));
        data
    }

    #[test]
    fn keeps_reconnects_and_closes() {
        let fake = Fake::default();
        let pause = |s| std::thread::sleep(Duration::from_secs(s));
        let link = Link::open(fake.clone()).unwrap();
        pause(1);
        assert_eq!(fake.take(), ["connect", "ping"]);
        link.print(job()).unwrap();
        assert_eq!(fake.take(), ["data"]);
        fake.up.store(false, SeqCst); // обрыв
        pause(3);
        assert_eq!(fake.take(), ["connect", "ping"]);
        fake.off.store(true, SeqCst);
        fake.up.store(false, SeqCst);
        pause(8);
        assert_eq!(fake.take(), ["notfound"]);
        fake.off.store(false, SeqCst);
        pause(7);
        assert_eq!(fake.take(), ["connect", "ping"]);
        link.close();
        assert_eq!(fake.take(), ["disconnect"]);
        assert!(link.print(job()).is_err());
    }

    #[test]
    fn retries_only_before_first_packet() {
        let fake = Fake { fail_write: true, ..Fake::default() };
        print_once(fake.clone(), &job()).unwrap();
        // Копия для print_once своя, общий только журнал.
        assert_eq!(fake.take(), ["connect", "disconnect", "connect", "data", "disconnect"]);
    }
}
