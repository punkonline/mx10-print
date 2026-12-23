#!/usr/bin/env python3
"""Печать на термопринтере MX10 ("кошачий принтер") по Bluetooth LE.

  python mx10.py scan                  найти принтер
  python mx10.py print фото.png        напечатать картинку или .txt
  python mx10.py serve                 сетевой IPP-принтер для операционной системы

Зависимости: pip install bleak pillow
Протокол взят из открытого проекта NaitLee/Cat-Printer (CC0).
"""
import argparse
import asyncio
import http.client
import io
import logging
import os
import queue
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from PIL import Image, ImageDraw, ImageFont, ImageOps

log = logging.getLogger("mx10")

WIDTH = 384                  # точек в строке (48 мм)
DPI = 203
PAPER_MM, SIDE = 57, 450   # ширина ленты, мм; боковое поле в сотых долях мм
MAX_HEIGHT = 20000           # защита от бесконечной ленты (~2,5 м)
MAX_BODY = 64 * 1024 * 1024  # максимальный размер задания

TX_UUID = "0000ae01-0000-1000-8000-00805f9b34fb"
RX_UUID = "0000ae02-0000-1000-8000-00805f9b34fb"
FLOW_PAUSE = b"\x51\x78\xae\x01\x01\x00\x10\x70\xff"
FLOW_RESUME = b"\x51\x78\xae\x01\x01\x00\x00\x00\xff"


# ---------------------------------------------------------------- протокол

def crc8(data):
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07 if crc & 0x80 else crc << 1) & 0xFF
    return crc


def command(code, payload):
    return (bytes([0x51, 0x78, code, 0, len(payload), 0]) + payload
            + bytes([crc8(payload), 0xFF]))


REVERSE = bytes(int(f"{i:08b}"[::-1], 2) for i in range(256))


def build_job(img, energy, speed, feed):
    """Чёрно-белая картинка шириной 384 -> поток команд принтера."""
    assert img.mode == "1" and img.width == WIDTH
    # В PIL 1 = белый, старший бит слева; принтеру нужно наоборот.
    raw = ImageOps.invert(img.convert("L")).convert("1", dither=Image.Dither.NONE).tobytes()
    row = WIDTH // 8
    out = bytearray()
    out += command(0xA3, b"\x00")                        # состояние
    out += bytes.fromhex("5178a3000100" "0000ff")        # начало печати
    out += command(0xA4, bytes([50]))                    # 200 dpi
    out += command(0xBD, bytes([speed]))
    out += command(0xAF, energy.to_bytes(2, "little"))   # нагрев
    out += command(0xBE, b"\x01")
    out += command(0xA9, b"\x00")
    out += command(0xA6, bytes.fromhex("aa551738445f5f5f44382c"))
    for y in range(img.height):
        out += command(0xA2, raw[y * row:(y + 1) * row].translate(REVERSE))
    out += command(0xA6, bytes.fromhex("aa55170000000000000017"))
    out += command(0xBD, bytes([8]))
    # У MX10 команда прогона бумаги работает плохо, поэтому печатаем пустые строки.
    out += command(0xA2, bytes(row)) * feed
    out += command(0xA3, b"\x00")
    return bytes(out)


# ---------------------------------------------------------------- картинки

def flatten(img):
    """Любая картинка -> оттенки серого на белом фоне."""
    img = ImageOps.exif_transpose(img)
    if img.mode in ("RGBA", "LA", "PA") or "transparency" in img.info:
        img = img.convert("RGBA")
        img = Image.alpha_composite(Image.new("RGBA", img.size, "white"), img)
    return img.convert("L")


def fit(img, dither=True):
    """Обрезать пустые поля и подогнать под ширину ленты. None = пустая страница."""
    img = flatten(img)
    box = ImageOps.invert(img).point(lambda v: 255 if v > 16 else 0).getbbox()
    if box is None:
        return None
    if WIDTH - 8 <= img.width <= round(PAPER_MM / 25.4 * DPI) + 8:
        # Страница под нашу ленту: масштаб сохраняем, боковые поля срезаем.
        img = img.crop((0, box[1], img.width, box[3]))
        page = Image.new("L", (WIDTH, img.height), 255)
        page.paste(img, ((WIDTH - img.width) // 2, 0))
    else:
        # Чужой формат (A4, фото): берём только содержимое и растягиваем на ленту.
        img = img.crop(box)
        height = max(1, round(img.height * WIDTH / img.width))
        if height > MAX_HEIGHT:
            raise ValueError("слишком длинная страница")
        page = img.resize((WIDTH, height), Image.Resampling.LANCZOS)
    page = page.crop((0, 0, WIDTH, min(page.height, MAX_HEIGHT)))
    if dither:
        return page.convert("1")
    return page.point(lambda v: 255 if v > 160 else 0).convert("1", dither=Image.Dither.NONE)


def scale(img, dither=True):
    """Картинка пользователя: вся целиком, по ширине ленты, без обрезки."""
    img = flatten(img)
    height = max(1, round(img.height * WIDTH / img.width))
    if height > MAX_HEIGHT:
        raise ValueError("слишком длинная картинка")
    img = img.resize((WIDTH, height), Image.Resampling.LANCZOS)
    if dither:
        return img.convert("1")
    return img.point(lambda v: 255 if v > 160 else 0).convert("1", dither=Image.Dither.NONE)


def load_font(size, path=None):
    for name in ([path] if path else [
            "DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "consola.ttf", "cour.ttf",
            "/System/Library/Fonts/Menlo.ttc"]):
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            pass
    raise SystemExit("Не найден шрифт. Укажите файл .ttf через --font")


def render_text(text, size=22, font_path=None):
    font = load_font(size, font_path)
    lines = []
    for line in text.expandtabs(4).splitlines() or [""]:
        current = ""
        for ch in line:
            if current and font.getlength(current + ch) > WIDTH:
                lines.append(current)
                current = ""
            current += ch
        lines.append(current)
    step = sum(font.getmetrics()) + 2
    if len(lines) * step > MAX_HEIGHT:
        raise ValueError("слишком длинный текст")
    img = Image.new("L", (WIDTH, len(lines) * step), 255)
    draw = ImageDraw.Draw(img)
    for i, line in enumerate(lines):
        draw.text((0, i * step), line, font=font, fill=0)
    return img


def parse_pwg(data):
    """Разбор PWG Raster (его присылает система при печати). Отдаёт страницы."""
    if data[:4] != b"RaS2":
        raise ValueError("это не PWG Raster")
    stream = io.BytesIO(data[4:])

    def read(n):
        chunk = stream.read(n)
        if len(chunk) != n:
            raise ValueError("задание обрезано")
        return chunk

    while header := stream.read(1796):
        if len(header) != 1796:
            raise ValueError("задание обрезано")
        width, height = struct.unpack_from(">2I", header, 372)
        bpp, line_len, _, space = struct.unpack_from(">4I", header, 388)
        if (bpp not in (8, 24) or space not in (3, 18, 19) or not 0 < width <= 5000
                or not 0 < height <= MAX_HEIGHT or line_len != width * bpp // 8):
            raise ValueError(f"неподдерживаемая страница {width}x{height}, {bpp} бит")
        pixel = bpp // 8
        white = b"\x00" if space == 3 else b"\xff"   # 3 = чернила (K)
        rows = bytearray()
        done = 0
        while done < height:
            repeat = read(1)[0] + 1
            line = bytearray()
            while len(line) < line_len:
                code = read(1)[0]
                if code < 128:
                    line += read(pixel) * (code + 1)
                elif code > 128:
                    line += read((257 - code) * pixel)
                else:
                    line += white * (line_len - len(line))
            if len(line) != line_len or done + repeat > height:
                raise ValueError("повреждённые данные растра")
            rows += line * repeat
            done += repeat
        img = Image.frombytes("RGB" if pixel == 3 else "L", (width, height), bytes(rows))
        yield ImageOps.invert(img) if space == 3 else img


# ---------------------------------------------------------------- Bluetooth

class Printer:
    """Соединение с принтером. Свой цикл asyncio в отдельном потоке."""

    RETRY = 5       # пауза перед повторным подключением, с
    KEEPALIVE = 10  # как часто проверять связь в простое, с

    def __init__(self, args):
        self.args = args
        self.client = None
        self.closing = False
        self.last_error = None
        self.loop = None
        self.keeper = None

    def open(self):
        """Подключиться сейчас и держать соединение до close()."""
        if self.args.fake or self.loop:
            return
        self._start_loop()
        self.keeper = asyncio.run_coroutine_threadsafe(self._keep(), self.loop)

    def close(self):
        if not self.loop:
            return
        self.closing = True
        if self.keeper:
            self.keeper.cancel()
        try:
            asyncio.run_coroutine_threadsafe(self._shutdown(), self.loop).result(8)
        except Exception as error:
            log.warning("при отключении: %s", error)
        self.loop.call_soon_threadsafe(self.loop.stop)
        self.thread.join(2)
        self.loop = None

    def _start_loop(self):
        self.loop = asyncio.new_event_loop()
        self.lock = asyncio.Lock()       # одна операция с принтером за раз
        self.resume = asyncio.Event()
        self.answered = asyncio.Event()
        self.thread = threading.Thread(target=self.loop.run_forever, daemon=True)
        self.thread.start()

    async def _find(self):
        from bleak import BleakScanner
        wanted = self.args.address
        device = await BleakScanner.find_device_by_filter(
            lambda d, adv: (d.address.lower() == wanted.lower()) if wanted
            else (adv.local_name or d.name or "").startswith("MX10"),
            timeout=10)
        if device is None:
            raise RuntimeError("принтер не найден: включите его и отключите от телефона")
        return device

    def _notify(self, _, packet):
        packet = bytes(packet)
        log.debug("от принтера: %s", packet.hex())
        if packet == FLOW_PAUSE:
            self.resume.clear()
        elif packet == FLOW_RESUME:
            self.resume.set()
        elif packet[2:3] == b"\xa3":
            self.answered.set()

    def _lost(self, client):
        if client is self.client:
            self.client = None
            self.resume.set()            # чтобы печать не ждала зря
            if not self.closing:
                log.warning("соединение с принтером потеряно")

    async def _connect(self):
        """Вызывать только под self.lock."""
        from bleak import BleakClient
        if self.client and self.client.is_connected:
            return
        await self._disconnect()
        client = BleakClient(await self._find(), disconnected_callback=self._lost)
        try:
            await client.connect()
            await client.start_notify(RX_UUID, self._notify)
        except BaseException:
            await client.disconnect()
            raise
        self.client = client
        self.resume.set()
        self.last_error = None
        log.info("принтер подключён")

    async def _disconnect(self):
        client, self.client = self.client, None
        if client:
            try:
                await client.disconnect()
            except Exception as error:
                log.debug("отключение: %s", error)

    async def _keep(self):
        """Держит соединение: подключает, проверяет и переподключает."""
        while not self.closing:
            connected = False
            try:
                async with self.lock:
                    await self._connect()
                    # Запрос состояния: проверка связи, ничего не печатает.
                    await self.client.write_gatt_char(
                        TX_UUID, command(0xA3, b"\x00"), response=False)
                connected = True
            except Exception as error:
                if str(error) != self.last_error:     # не засорять журнал
                    self.last_error = str(error)
                    log.warning("нет связи: %s. Пробую снова", str(error) or type(error).__name__)
                async with self.lock:
                    await self._disconnect()
            # Ждём, но после обрыва переподключаемся раньше.
            for _ in range(self.KEEPALIVE if connected else self.RETRY):
                await asyncio.sleep(1)
                if connected and not self.client:
                    break

    async def _shutdown(self):
        try:
            await asyncio.wait_for(self.lock.acquire(), 3)
        except asyncio.TimeoutError:
            pass                          # идёт печать, прерываем
        if self.client:
            await self._disconnect()
            log.info("принтер отключён")

    async def _send(self, data):
        async with self.lock:
            # Пока не отправлено ни одного пакета, повторять безопасно.
            for attempt in (1, 2, 3):
                try:
                    await self._connect()
                    client = self.client
                    char = client.services.get_characteristic(TX_UUID)
                    size = max(20, min(char.max_write_without_response_size, 200))
                    self.answered.clear()
                    await client.write_gatt_char(char, data[:size], response=False)
                    break
                except Exception as error:
                    await self._disconnect()
                    if attempt == 3:
                        raise
                    log.warning("попытка %d не удалась: %s", attempt, error)
                    await asyncio.sleep(2)
            # Дальше без повторов, иначе чек напечатается дважды.
            for i in range(size, len(data), size):
                await asyncio.sleep(0.02)
                await asyncio.wait_for(self.resume.wait(), 30)
                if client is not self.client:
                    raise RuntimeError("связь оборвалась во время печати")
                if i + size >= len(data):
                    self.answered.clear()
                await client.write_gatt_char(char, data[i:i + size], response=False)
            try:
                await asyncio.wait_for(self.answered.wait(), 15)
            except asyncio.TimeoutError:
                log.warning("принтер не подтвердил окончание печати")
            await asyncio.sleep(2)

    def print_image(self, img):
        a = self.args
        data = build_job(img, a.energy, a.speed, a.feed)
        if a.fake:
            img.save(a.fake)
            with open(a.fake + ".bin", "wb") as f:
                f.write(data)
            log.info("режим без принтера: %s (%d строк)", a.fake, img.height)
            return
        temporary = self.loop is None     # разовая печать из командной строки
        if temporary:
            self._start_loop()
        try:
            asyncio.run_coroutine_threadsafe(self._send(data), self.loop).result()
            log.info("напечатано строк: %d", img.height)
        finally:
            if temporary:
                self.close()


# ---------------------------------------------------------------- IPP-сервер

# теги значений IPP
INT, BOOL, ENUM, RESOLUTION, RANGE, COLLECTION = 0x21, 0x22, 0x23, 0x32, 0x33, 0x34
TEXT, NAME, KEYWORD, URI, CHARSET, LANG, MIME = 0x41, 0x42, 0x44, 0x45, 0x47, 0x48, 0x49
PAPER_LENGTHS = (100, 40, 60, 150, 200, 300)   # мм; первый — по умолчанию


def encode_value(tag, value):
    if tag in (INT, ENUM):
        return struct.pack(">i", value)
    if tag == BOOL:
        return bytes([value])
    if tag == RESOLUTION:
        return struct.pack(">iiB", value, value, 3)
    if tag == RANGE:
        return struct.pack(">ii", *value)
    return value.encode()


def attr(name, tag, *values):
    out = bytearray()
    for i, value in enumerate(values):
        key = name.encode() if i == 0 else b""
        if tag == COLLECTION:
            out += struct.pack(">BH", tag, len(key)) + key + b"\x00\x00"
            for member, mtag, mvalue in value:
                out += struct.pack(">BHH", 0x4A, 0, len(member)) + member.encode()
                if mtag == COLLECTION:
                    out += attr("", COLLECTION, mvalue)
                else:
                    raw = encode_value(mtag, mvalue)
                    out += struct.pack(">BHH", mtag, 0, len(raw)) + raw
            out += struct.pack(">BHH", 0x37, 0, 0)
        else:
            raw = encode_value(tag, value)
            out += (struct.pack(">BH", tag, len(key)) + key
                    + struct.pack(">H", len(raw)) + raw)
    return bytes(out)


def media_name(mm):
    return f"custom_{PAPER_MM}x{mm}mm_{PAPER_MM}x{mm}mm"


def media_col(mm):
    size = [("x-dimension", INT, PAPER_MM * 100), ("y-dimension", INT, mm * 100)]
    return [("media-size", COLLECTION, size),
            ("media-size-name", KEYWORD, media_name(mm)),
            ("media-top-margin", INT, 0), ("media-bottom-margin", INT, 0),
            ("media-left-margin", INT, SIDE), ("media-right-margin", INT, SIDE),
            ("media-source", KEYWORD, "main"), ("media-type", KEYWORD, "stationery")]


class Service:
    def __init__(self, printer, port):
        self.printer = printer
        self.uri = f"ipp://127.0.0.1:{port}/ipp/print"
        self.started = time.time()
        self.jobs = {}
        self.lock = threading.Lock()
        self.queue = queue.Queue()
        self.next_id = 1
        threading.Thread(target=self.worker, daemon=True).start()

    def worker(self):
        while True:
            job = self.queue.get()
            with self.lock:
                if job["state"] != 3:        # отменено, пока ждало
                    continue
                job["state"] = 5
            try:
                self.run(job)
                job["state"] = 9
            except Exception as error:       # сервер должен жить дальше
                log.error("задание %d: %s", job["id"], error)
                job["state"], job["message"] = 8, str(error)
            job.pop("data", None)

    def run(self, job):
        data = job["data"]
        if data[:4] == b"RaS2":
            pages = parse_pwg(data)
        else:
            pages = [Image.open(io.BytesIO(data))]
        images = (fit(page, not self.printer.args.no_dither) for page in pages)
        images = [img for img in images if img is not None]
        reverse = self.printer.args.reverse
        log.info("задание %d: страниц %d, порядок %s", job["id"], len(images),
                 "обратный" if reverse else "как прислан")
        if reverse:
            images.reverse()
        for img in images:
            for _ in range(job["copies"]):
                self.printer.print_image(img)

    def printer_attributes(self):
        state = 4 if any(j["state"] == 5 for j in self.jobs.values()) else 3
        formats = ("image/pwg-raster", "image/png", "image/jpeg")
        return b"".join([
            attr("printer-uri-supported", URI, self.uri),
            attr("uri-security-supported", KEYWORD, "none"),
            attr("uri-authentication-supported", KEYWORD, "none"),
            attr("printer-name", NAME, "MX10"),
            attr("printer-info", TEXT, "MX10 thermal printer"),
            attr("printer-location", TEXT, "USB desk"),
            attr("printer-make-and-model", TEXT, "MX10 Thermal"),
            attr("printer-device-id", TEXT, "MFG:MX;MDL:MX10;CMD:PWGRaster;"),
            attr("printer-uuid", URI, "urn:uuid:6d783130-0000-4000-8000-000000000001"),
            attr("printer-more-info", URI, self.uri.replace("ipp:", "http:")),
            attr("printer-state", ENUM, state),
            attr("printer-state-reasons", KEYWORD, "none"),
            attr("printer-is-accepting-jobs", BOOL, True),
            attr("printer-up-time", INT, int(time.time() - self.started) + 1),
            attr("queued-job-count", INT,
                 sum(j["state"] < 7 for j in self.jobs.values())),
            attr("ipp-versions-supported", KEYWORD, "1.1", "2.0"),
            attr("ipp-features-supported", KEYWORD, "ipp-everywhere"),
            attr("operations-supported", ENUM, 2, 4, 5, 6, 8, 9, 10, 11),
            attr("charset-configured", CHARSET, "utf-8"),
            attr("charset-supported", CHARSET, "utf-8"),
            attr("natural-language-configured", LANG, "en"),
            attr("generated-natural-language-supported", LANG, "en"),
            attr("document-format-default", MIME, "image/pwg-raster"),
            attr("document-format-supported", MIME, *formats),
            attr("compression-supported", KEYWORD, "none"),
            attr("pdl-override-supported", KEYWORD, "attempted"),
            attr("multiple-document-jobs-supported", BOOL, False),
            attr("multiple-operation-time-out", INT, 60),
            attr("job-creation-attributes-supported", KEYWORD,
                 "copies", "media", "media-col"),
            attr("color-supported", BOOL, False),
            attr("print-color-mode-default", KEYWORD, "monochrome"),
            attr("print-color-mode-supported", KEYWORD, "monochrome"),
            attr("copies-default", INT, 1),
            attr("copies-supported", RANGE, (1, 20)),
            attr("sides-default", KEYWORD, "one-sided"),
            attr("sides-supported", KEYWORD, "one-sided"),
            attr("orientation-requested-default", ENUM, 3),
            attr("orientation-requested-supported", ENUM, 3),
            attr("output-bin-default", KEYWORD, "face-down"),
            attr("output-bin-supported", KEYWORD, "face-down"),
            attr("print-quality-default", ENUM, 4),
            attr("print-quality-supported", ENUM, 4),
            attr("printer-resolution-default", RESOLUTION, DPI),
            attr("printer-resolution-supported", RESOLUTION, DPI),
            attr("pwg-raster-document-resolution-supported", RESOLUTION, DPI),
            attr("pwg-raster-document-type-supported", KEYWORD, "sgray_8"),
            attr("pwg-raster-document-sheet-back", KEYWORD, "normal"),
            attr("media-default", KEYWORD, media_name(PAPER_LENGTHS[0])),
            attr("media-ready", KEYWORD, media_name(PAPER_LENGTHS[0])),
            attr("media-supported", KEYWORD, *map(media_name, PAPER_LENGTHS)),
            attr("media-col-default", COLLECTION, media_col(PAPER_LENGTHS[0])),
            attr("media-col-ready", COLLECTION, media_col(PAPER_LENGTHS[0])),
            attr("media-col-database", COLLECTION, *map(media_col, PAPER_LENGTHS)),
            attr("media-col-supported", KEYWORD, "media-size", "media-size-name",
                 "media-top-margin", "media-bottom-margin", "media-left-margin",
                 "media-right-margin", "media-source", "media-type"),
            attr("media-size-supported", COLLECTION, *[
                [("x-dimension", INT, PAPER_MM * 100), ("y-dimension", INT, mm * 100)]
                for mm in PAPER_LENGTHS]),
            attr("media-source-supported", KEYWORD, "main"),
            attr("media-type-supported", KEYWORD, "stationery"),
            attr("media-top-margin-supported", INT, 0),
            attr("media-bottom-margin-supported", INT, 0),
            attr("media-left-margin-supported", INT, SIDE),
            attr("media-right-margin-supported", INT, SIDE),
        ])

    def job_attributes(self, job):
        reason = {3: "none", 5: "job-printing", 7: "job-canceled-by-user",
                  8: "aborted-by-system", 9: "job-completed-successfully",
                  4: "job-incoming"}[job["state"]]
        return b"\x02" + b"".join([
            attr("job-id", INT, job["id"]),
            attr("job-uri", URI, f"{self.uri}/{job['id']}"),
            attr("job-printer-uri", URI, self.uri),
            attr("job-name", NAME, "job"),
            attr("job-state", ENUM, job["state"]),
            attr("job-state-reasons", KEYWORD, reason),
            attr("job-state-message", TEXT, job.get("message", "")[:200]),
        ])

    def handle(self, body):
        """Запрос IPP -> ответ IPP."""
        version, op, request_id = body[:2], *struct.unpack_from(">HI", body, 2)
        attrs, pos, name = {}, 8, b""
        while True:
            tag = body[pos]
            pos += 1
            if tag == 3:
                break
            if tag < 0x10:
                continue
            n = struct.unpack_from(">H", body, pos)[0]
            new_name = body[pos + 2:pos + 2 + n]
            pos += 2 + n
            v = struct.unpack_from(">H", body, pos)[0]
            value = body[pos + 2:pos + 2 + v]
            pos += 2 + v
            name = new_name or name
            attrs.setdefault(name.decode("ascii", "replace"), value)
        data = body[pos:]

        def number(key, default):
            raw = attrs.get(key, b"")
            return struct.unpack(">i", raw)[0] if len(raw) == 4 else default

        def reply(status, groups=b""):
            return (version + struct.pack(">HI", status, request_id) + b"\x01"
                    + attr("attributes-charset", CHARSET, "utf-8")
                    + attr("attributes-natural-language", LANG, "en")
                    + groups + b"\x03")

        job_id = number("job-id", 0)
        if not job_id and "job-uri" in attrs:
            tail = attrs["job-uri"].rsplit(b"/", 1)[-1]
            job_id = int(tail) if tail.isdigit() else 0
        log.debug("IPP операция 0x%04x, %d байт данных", op, len(data))

        if op == 0x000B:                                   # Get-Printer-Attributes
            return reply(0, b"\x04" + self.printer_attributes())
        if op == 0x0004:                                   # Validate-Job
            return reply(0)
        with self.lock:
            if op in (0x0002, 0x0005):                     # Print-Job, Create-Job
                if op == 0x0002 and not data:
                    return reply(0x0400)
                job = {"id": self.next_id, "state": 4,
                       "copies": min(max(number("copies", 1), 1), 20)}
                self.next_id += 1
                self.jobs[job["id"]] = job
                for old in list(self.jobs)[:-50]:          # короткая история
                    if self.jobs[old]["state"] >= 7:
                        del self.jobs[old]
                if op == 0x0002:
                    job.update(data=data, state=3)
                    self.queue.put(job)
                return reply(0, self.job_attributes(job))
            if op == 0x000A:                               # Get-Jobs
                done = attrs.get("which-jobs") == b"completed"
                return reply(0, b"".join(self.job_attributes(j) for j in self.jobs.values()
                                         if (j["state"] >= 7) == done))
            job = self.jobs.get(job_id)
            if op in (0x0006, 0x0008, 0x0009):
                if job is None:
                    return reply(0x0406)
                if op == 0x0006:                           # Send-Document
                    if job["state"] != 4:
                        return reply(0x0404)
                    if data:
                        job.update(data=data, state=3)
                        self.queue.put(job)
                    else:
                        job["state"] = 9
                if op == 0x0008:                           # Cancel-Job
                    if job["state"] not in (3, 4):
                        return reply(0x0404)
                    job["state"] = 7
                    job.pop("data", None)
                return reply(0, self.job_attributes(job))
        return reply(0x0501)


def make_handler(service):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        timeout = 60

        def read_body(self):
            if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
                body = bytearray()
                while size := int(self.rfile.readline(100).split(b";")[0], 16):
                    if size < 0 or len(body) + size > MAX_BODY:
                        raise ValueError("слишком большое задание")
                    body += self.rfile.read(size)
                    self.rfile.readline(10)
                while self.rfile.readline(1000).strip():
                    pass
                return bytes(body)
            size = int(self.headers.get("Content-Length", 0))
            if not 0 <= size <= MAX_BODY:
                raise ValueError("слишком большое задание")
            return self.rfile.read(size)

        def do_POST(self):
            # Только настоящий IPP: веб-страница из браузера такой запрос не отправит.
            if self.headers.get("Content-Type", "").split(";")[0] != "application/ipp":
                self.close_connection = True
                return self.send_error(415)
            try:
                answer = service.handle(self.read_body())
            except (ValueError, IndexError, struct.error) as error:
                log.warning("плохой запрос: %s", error)
                self.close_connection = True
                return self.send_error(400)
            self.send_response(200)
            self.send_header("Content-Type", "application/ipp")
            self.send_header("Content-Length", str(len(answer)))
            self.end_headers()
            self.wfile.write(answer)

        def log_message(self, fmt, *a):
            log.debug(fmt, *a)

    return Handler


# ---------------------------------------------------------------- запуск

def send_to_server(port, img):
    """Отдать страницу запущенному serve. False, если он не запущен."""
    png = io.BytesIO()
    img.save(png, "PNG")
    body = (struct.pack(">BBHI", 2, 0, 0x0002, 1) + b"\x01"
            + attr("attributes-charset", CHARSET, "utf-8")
            + attr("attributes-natural-language", LANG, "en")
            + attr("printer-uri", URI, f"ipp://127.0.0.1:{port}/ipp/print")
            + attr("document-format", MIME, "image/png")
            + b"\x03" + png.getvalue())
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        conn.connect()
    except OSError:
        return False
    try:
        conn.request("POST", "/ipp/print", body, {"Content-Type": "application/ipp"})
        answer = conn.getresponse()
        if answer.status != 200 or answer.read()[2:4] != b"\x00\x00":
            raise SystemExit("Принтер отклонил задание")
    finally:
        conn.close()
    return True

async def scan():
    from bleak import BleakScanner
    found = await BleakScanner.discover(timeout=8, return_adv=True)
    for device, adv in found.values():
        name = adv.local_name or device.name
        if name:
            print(f"{device.address}  {name}")


def number_in(low, high):
    def check(text):
        value = int(text, 0)
        if not low <= value <= high:
            raise argparse.ArgumentTypeError(f"нужно от {low} до {high}")
        return value
    return check


def main():
    p = argparse.ArgumentParser(description="Печать на MX10")
    p.add_argument("--address", help="адрес из scan (если не задан, ищется имя MX10)")
    p.add_argument("--energy", type=number_in(1, 0xFFFF), default=0x3000,
                   help="нагрев 1..65535: больше = чернее (по умолчанию 0x3000)")
    p.add_argument("--speed", type=number_in(4, 255), default=32,
                   help="чем больше, тем медленнее")
    p.add_argument("--feed", type=number_in(0, 1000), default=100,
                   help="прогон после печати, в точках")
    p.add_argument("--no-dither", action="store_true", help="без полутонов (чёткий текст)")
    p.add_argument("--reverse", action="store_true", help="печатать страницы в обратном порядке")
    p.add_argument("--fake", metavar="PNG", help="не печатать, а сохранить картинку")
    p.add_argument("--log", help="писать журнал в файл")
    p.add_argument("-v", "--verbose", action="store_true")
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("scan", help="найти устройства Bluetooth")
    pr = sub.add_parser("print", help="напечатать файл")
    pr.add_argument("file")
    pr.add_argument("--preview", metavar="PNG", help="не печатать, а сохранить превью")
    pr.add_argument("--font")
    pr.add_argument("--port", type=number_in(1, 65535),
                    help="сначала попробовать очередь запущенного serve")
    pr.add_argument("--size", type=number_in(8, 100), default=22)
    sv = sub.add_parser("serve", help="запустить IPP-принтер")
    sv.add_argument("--port", type=number_in(1, 65535), default=8631)
    sv.add_argument("--stop-on-stdin", action="store_true",
                    help="остановиться, когда закроется стандартный ввод")
    args = p.parse_args()

    logging.basicConfig(level=logging.DEBUG if args.verbose else logging.INFO,
                        format="%(asctime)s %(message)s", filename=args.log)
    logging.getLogger("bleak").setLevel(logging.WARNING)
    logging.getLogger("PIL").setLevel(logging.WARNING)

    if args.cmd == "scan":
        asyncio.run(scan())
    elif args.cmd == "print":
        if os.path.splitext(args.file)[1].lower() == ".txt":
            with open(args.file, encoding="utf-8-sig") as f:
                img = fit(render_text(f.read(), args.size, args.font), not args.no_dither)
        else:
            img = scale(Image.open(args.file), not args.no_dither)
        if img is None:
            raise SystemExit("Пустая страница, печатать нечего")
        if args.preview:
            img.save(args.preview, "PNG")
            return
        if not (args.port and send_to_server(args.port, img)):
            Printer(args).print_image(img)
    else:
        printer = Printer(args)
        service = Service(printer, args.port)
        server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(service))
        log.info("принтер доступен: %s", service.uri)
        printer.open()                    # только после того, как порт занят нами
        if args.stop_on_stdin:
            def wait_for_stop():
                sys.stdin.buffer.read()
                server.shutdown()
            threading.Thread(target=wait_for_stop, daemon=True).start()
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.server_close()
            printer.close()


if __name__ == "__main__":
    sys.exit(main())
