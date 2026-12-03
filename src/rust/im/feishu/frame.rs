//! 飞书长连接的帧（pbbp2.Frame，proto2）手写编解码，不引 prost。
//! 字段号来自官方 Go SDK `ws/pbbp2.pb.go`：
//! SeqID=1 u64、LogID=2 u64、service=3 i32、method=4 i32（0 控制帧 / 1 数据帧）、
//! headers=5 repeated Header{key=1, value=2}、payload_encoding=6、payload_type=7、payload=8 bytes、LogIDNew=9。

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<(String, String)>,
    pub payload_encoding: Option<String>,
    pub payload_type: Option<String>,
    pub payload: Option<Vec<u8>>,
    pub log_id_new: Option<String>,
}

pub const METHOD_CONTROL: i32 = 0;
pub const METHOD_DATA: i32 = 1;

impl Frame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// 心跳：控制帧，header type=ping。
    pub fn ping(service: i32) -> Self {
        Frame { method: METHOD_CONTROL, service, headers: vec![("type".into(), "ping".into())], ..Default::default() }
    }

    /// 回 ack：原帧回写，headers 追加 biz_rt，payload 换成 {"code":..,"headers":null,"data":base64(响应)}。
    pub fn ack(&self, code: u16, response: &serde_json::Value, biz_rt_ms: u64) -> Self {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(response.to_string());
        let body = serde_json::json!({ "code": code, "headers": null, "data": data });
        let mut frame = self.clone();
        frame.headers.push(("biz_rt".into(), biz_rt_ms.to_string()));
        frame.payload = Some(body.to_string().into_bytes());
        frame
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint_field(&mut out, 1, self.seq_id);
        put_varint_field(&mut out, 2, self.log_id);
        // proto2 int32 负数按 64 位补码编码
        put_varint_field(&mut out, 3, self.service as i64 as u64);
        put_varint_field(&mut out, 4, self.method as i64 as u64);
        for (k, v) in &self.headers {
            let mut h = Vec::new();
            put_bytes_field(&mut h, 1, k.as_bytes());
            put_bytes_field(&mut h, 2, v.as_bytes());
            put_bytes_field(&mut out, 5, &h);
        }
        if let Some(s) = &self.payload_encoding {
            put_bytes_field(&mut out, 6, s.as_bytes());
        }
        if let Some(s) = &self.payload_type {
            put_bytes_field(&mut out, 7, s.as_bytes());
        }
        if let Some(p) = &self.payload {
            put_bytes_field(&mut out, 8, p);
        }
        if let Some(s) = &self.log_id_new {
            put_bytes_field(&mut out, 9, s.as_bytes());
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        let mut frame = Frame::default();
        let mut r = Reader { buf, pos: 0 };
        while !r.done() {
            let (field, wire) = r.key()?;
            match (field, wire) {
                (1, 0) => frame.seq_id = r.varint()?,
                (2, 0) => frame.log_id = r.varint()?,
                (3, 0) => frame.service = r.varint()? as i32,
                (4, 0) => frame.method = r.varint()? as i32,
                (5, 2) => {
                    let bytes = r.bytes()?;
                    let mut h = Reader { buf: bytes, pos: 0 };
                    let (mut key, mut value) = (String::new(), String::new());
                    while !h.done() {
                        match h.key()? {
                            (1, 2) => key = h.string()?,
                            (2, 2) => value = h.string()?,
                            (_, w) => h.skip(w)?,
                        }
                    }
                    frame.headers.push((key, value));
                }
                (6, 2) => frame.payload_encoding = Some(r.string()?),
                (7, 2) => frame.payload_type = Some(r.string()?),
                (8, 2) => frame.payload = Some(r.bytes()?.to_vec()),
                (9, 2) => frame.log_id_new = Some(r.string()?),
                (_, w) => r.skip(w)?,
            }
        }
        Ok(frame)
    }
}

/// 数据帧分片拼接：header sum>1 时按 message_id 缓存，按 seq（从 0 起）拼起来；超过 ttl 没拼齐就丢掉。
#[derive(Default)]
pub struct Assembler {
    parts: std::collections::HashMap<String, (std::time::Instant, Vec<Option<Vec<u8>>>)>,
}

impl Assembler {
    /// 收一帧；拼齐了返回完整 payload。
    pub fn push(&mut self, frame: &Frame, now: std::time::Instant, ttl: std::time::Duration) -> Option<Vec<u8>> {
        self.parts.retain(|_, (since, _)| now.duration_since(*since) < ttl);
        let payload = frame.payload.clone().unwrap_or_default();
        let sum: usize = frame.header("sum").and_then(|s| s.parse().ok()).unwrap_or(1);
        if sum <= 1 {
            return Some(payload);
        }
        let seq: usize = frame.header("seq").and_then(|s| s.parse().ok())?;
        let id = frame.header("message_id")?.to_string();
        let entry = self.parts.entry(id.clone()).or_insert_with(|| (now, vec![None; sum]));
        if seq >= entry.1.len() {
            return None;
        }
        entry.1[seq] = Some(payload);
        if entry.1.iter().all(Option::is_some) {
            let (_, parts) = self.parts.remove(&id)?;
            return Some(parts.into_iter().flatten().flatten().collect());
        }
        None
    }
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, u64::from(field) << 3);
    put_varint(out, v);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_varint(out, (u64::from(field) << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos).ok_or("帧截断（varint）")?;
            self.pos += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err("varint 过长".into())
    }

    fn key(&mut self) -> Result<(u32, u8), String> {
        let k = self.varint()?;
        Ok(((k >> 3) as u32, (k & 7) as u8))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.varint()? as usize;
        let end = self.pos.checked_add(len).filter(|&e| e <= self.buf.len()).ok_or("帧截断（bytes）")?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn string(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|e| e.to_string())
    }

    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            0 => self.varint().map(|_| ()),
            1 => self.advance(8),
            2 => self.bytes().map(|_| ()),
            5 => self.advance(4),
            w => Err(format!("不支持的 wire type {w}")),
        }
    }

    fn advance(&mut self, n: usize) -> Result<(), String> {
        if self.pos + n > self.buf.len() {
            return Err("帧截断".into());
        }
        self.pos += n;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_bytes_decode() {
        // SeqID=1, LogID=2, service=300, method=1, headers {type: event}, payload "{}"
        let bytes = [
            0x08, 0x01, 0x10, 0x02, 0x18, 0xac, 0x02, 0x20, 0x01, 0x2a, 0x0d, 0x0a, 0x04, b't', b'y', b'p', b'e', 0x12, 0x05,
            b'e', b'v', b'e', b'n', b't', 0x42, 0x02, b'{', b'}',
        ];
        let f = Frame::decode(&bytes).unwrap();
        assert_eq!((f.seq_id, f.log_id, f.service, f.method), (1, 2, 300, 1));
        assert_eq!(f.header("type"), Some("event"));
        assert_eq!(f.payload.as_deref(), Some(&b"{}"[..]));
        assert_eq!(f.encode(), bytes);
    }

    #[test]
    fn roundtrip_with_all_fields_and_big_numbers() {
        let f = Frame {
            seq_id: u64::MAX,
            log_id: 1 << 40,
            service: -5,
            method: METHOD_DATA,
            headers: vec![("message_id".into(), "m1".into()), ("sum".into(), "2".into())],
            payload_encoding: Some("".into()),
            payload_type: Some("json".into()),
            payload: Some("中文".as_bytes().to_vec()),
            log_id_new: Some("x".into()),
        };
        assert_eq!(Frame::decode(&f.encode()).unwrap(), f);
    }

    #[test]
    fn unknown_fields_are_skipped_and_truncation_is_an_error() {
        let mut bytes = Frame::ping(7).encode();
        bytes.extend_from_slice(&[0x58, 0x05]); // field 11 varint
        assert_eq!(Frame::decode(&bytes).unwrap(), Frame::ping(7));
        let good = Frame { payload: Some(vec![1, 2, 3]), ..Default::default() }.encode();
        assert!(Frame::decode(&good[..good.len() - 1]).is_err());
    }

    fn part(id: &str, sum: usize, seq: usize, data: &str) -> Frame {
        Frame {
            method: METHOD_DATA,
            headers: vec![("message_id".into(), id.into()), ("sum".into(), sum.to_string()), ("seq".into(), seq.to_string())],
            payload: Some(data.as_bytes().to_vec()),
            ..Default::default()
        }
    }

    #[test]
    fn fragments_are_joined_in_seq_order_and_expire() {
        use std::time::{Duration, Instant};
        let ttl = Duration::from_secs(5);
        let t0 = Instant::now();
        let mut a = Assembler::default();
        assert_eq!(a.push(&Frame { payload: Some(b"whole".to_vec()), ..Default::default() }, t0, ttl), Some(b"whole".to_vec()));
        assert_eq!(a.push(&part("m", 3, 2, "C"), t0, ttl), None);
        assert_eq!(a.push(&part("m", 3, 0, "A"), t0, ttl), None);
        assert_eq!(a.push(&part("m", 3, 1, "B"), t0, ttl), Some(b"ABC".to_vec()));
        // 过期的半截不会和新的拼在一起
        assert_eq!(a.push(&part("n", 2, 0, "x"), t0, ttl), None);
        assert_eq!(a.push(&part("n", 2, 1, "y"), t0 + Duration::from_secs(6), ttl), None);
        assert_eq!(a.push(&part("bad", 2, 5, "z"), t0, ttl), None);
    }

    #[test]
    fn ack_keeps_frame_and_wraps_response() {
        use base64::Engine;
        let f = Frame { seq_id: 9, method: METHOD_DATA, headers: vec![("type".into(), "event".into())], ..Default::default() };
        let ack = f.ack(200, &serde_json::json!({"toast": {"type": "info"}}), 12);
        assert_eq!(ack.seq_id, 9);
        assert_eq!(ack.header("biz_rt"), Some("12"));
        let body: serde_json::Value = serde_json::from_slice(ack.payload.as_ref().unwrap()).unwrap();
        assert_eq!(body["code"], 200);
        assert!(body["headers"].is_null());
        let data = base64::engine::general_purpose::STANDARD.decode(body["data"].as_str().unwrap()).unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&data).unwrap()["toast"]["type"], "info");
    }
}
