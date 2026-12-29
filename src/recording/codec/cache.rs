//! One capability scan per machine. Menu changes are lookups, never FFmpeg jobs.
//! Bind the chosen board to its current DXGI index only when opening a stream.
use super::{Codec, Encoder, EncoderDevice, EncoderProbe, Rate};
use crate::{
    gpu::{self, Adapter},
    storage,
};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    sync::{Arc, Mutex, OnceLock},
};

const FILE: &str = "encoder-cache.ini";
const LIMIT: usize = 1024;
static CURRENT: Mutex<Option<Arc<Inventory>>> = Mutex::new(None);
// Only workers take this lock. A slow driver must never hold up the UI thread.
static SCAN: Mutex<()> = Mutex::new(());

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325u64, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

fn cpu() -> u64 {
    static ID: OnceLock<u64> = OnceLock::new();
    *ID.get_or_init(|| {
        use std::arch::x86_64::__cpuid;
        let mut bytes = Vec::from(__cpuid(1).eax.to_le_bytes());
        if __cpuid(0x80000000).eax >= 0x80000004 {
            for leaf in 0x80000002..=0x80000004 {
                let r = __cpuid(leaf);
                for n in [r.eax, r.ebx, r.ecx, r.edx] {
                    bytes.extend(n.to_le_bytes());
                }
            }
        }
        checksum(&bytes)
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Id(u32, u64);

impl Id {
    const CPU: Self = Self(0, 0);
    fn gpu(a: &Adapter, list: &[Adapter]) -> Self {
        // A board with no unique persistent key can only be identified in this session.
        let ambiguous = a.key == 0 || list.iter().filter(|b| b.key == a.key).count() != 1;
        Self(a.vendor, if ambiguous { a.luid } else { a.key })
    }
    fn engine(self) -> Option<Encoder> {
        if self == Self::CPU { Some(Encoder::Cpu) } else { Encoder::for_vendor(self.0) }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Caps {
    encode: u32,
    decode: u32,
}

impl Caps {
    fn allows(self, p: EncoderProbe) -> bool {
        self.encode & (1 << p.codec as u32) != 0
    }
}

pub(crate) struct Inventory {
    boards: BTreeMap<Id, Caps>,
    // The reference scan identifies codecs. Some drivers impose additional
    // limits on size, rate or VBV. Remember first-use checks separately.
    outputs: Mutex<BTreeMap<u64, bool>>,
    persistent: bool,
}

fn reference(codec: Codec) -> EncoderProbe {
    EncoderProbe { codec, size: [1920, 1080], rate: Rate::FPS_60, mbps: 25., devices: u32::MAX }
}

fn output_key(id: Id, p: EncoderProbe) -> u64 {
    let [w, h] = p.size;
    let Rate { num, den } = p.rate;
    checksum(format!("{}:{}:{}:{w}:{h}:{num}:{den}:{}", id.0, id.1, p.codec as u32, p.mbps.to_bits()).as_bytes())
}

impl Inventory {
    fn empty(adapters: &[Adapter]) -> Self {
        let mut boards = BTreeMap::from([(Id::CPU, Caps::default())]);
        let mut persistent = true;
        for a in adapters {
            let id = Id::gpu(a, adapters);
            persistent &= a.key != 0 && adapters.iter().filter(|b| b.key == a.key).count() == 1;
            boards.insert(id, Caps::default());
        }
        Self { boards, outputs: Mutex::default(), persistent }
    }

    fn matches(&self, adapters: &[Adapter]) -> bool {
        self.boards.len() == adapters.len() + 1
            && adapters.iter().all(|a| self.boards.contains_key(&Id::gpu(a, adapters)))
    }

    fn encode(&self, outputs: &BTreeMap<u64, bool>) -> String {
        // Increment the schema if the trial flags or bit assignments change.
        let mut s = format!("halcyon-vision-encoders-1 {:016x}\n", cpu());
        for (&Id(vendor, key), caps) in &self.boards {
            writeln!(s, "{vendor:04x} {key:016x} {} {}", caps.encode, caps.decode).unwrap();
        }
        for (key, &ok) in outputs {
            writeln!(s, "{key:016x} {}", u8::from(ok)).unwrap();
        }
        format!("{s}#{:016x}\n", checksum(s.as_bytes()))
    }

    fn decode(adapters: &[Adapter], s: &str) -> Option<Self> {
        let mut result = Self::empty(adapters);
        let (body, sum) = s.rsplit_once('#')?;
        if !result.persistent || u64::from_str_radix(sum.trim(), 16).ok()? != checksum(body.as_bytes()) {
            return None;
        }
        let mut lines = body.lines();
        if lines.next()? != format!("halcyon-vision-encoders-1 {:016x}", cpu()) {
            return None;
        }
        for (&id, caps) in &mut result.boards {
            let mut fields = lines.next()?.split_whitespace();
            if u32::from_str_radix(fields.next()?, 16).ok()? != id.0
                || u64::from_str_radix(fields.next()?, 16).ok()? != id.1
            {
                return None;
            }
            caps.encode = fields.next()?.parse().ok()?;
            caps.decode = fields.next()?.parse().ok()?;
            if fields.next().is_some() || (caps.encode | caps.decode) > 15 {
                return None;
            }
        }
        let outputs = result.outputs.get_mut().ok()?;
        for line in lines {
            let (key, value) = line.split_once(' ')?;
            let ok = match value {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            if outputs.len() >= LIMIT || outputs.insert(u64::from_str_radix(key, 16).ok()?, ok).is_some() {
                return None;
            }
        }
        Some(result)
    }

    fn save(&self) {
        if self.persistent {
            let text = self.encode(&self.outputs.lock().unwrap());
            let _ = storage::save(FILE, &text);
        }
    }

    pub fn cached(adapters: &[Adapter]) -> Option<Arc<Self>> {
        let mut current = CURRENT.lock().unwrap();
        if let Some(found) = current.as_ref().filter(|i| i.matches(adapters)) {
            return Some(found.clone());
        }
        let file = storage::output(storage::data().join(FILE)).ok()?;
        if fs::metadata(&file).ok()?.len() > 65536 {
            return None;
        }
        let found = Arc::new(Self::decode(adapters, &fs::read_to_string(file).ok()?)?);
        *current = Some(found.clone());
        Some(found)
    }

    pub fn get(adapters: &[Adapter]) -> Arc<Self> {
        if let Some(found) = Self::cached(adapters) {
            return found;
        }
        let _scan = SCAN.lock().unwrap();
        if let Some(found) = Self::cached(adapters) {
            return found;
        }
        let mut result = Self::empty(adapters);
        for (&id, caps) in &mut result.boards {
            let index = if id == Id::CPU {
                0
            } else {
                let a = adapters.iter().find(|a| Id::gpu(a, adapters) == id).unwrap();
                let (vendor, index, decode) = gpu::codec_info(a.luid);
                if vendor != a.vendor || vendor == 0 {
                    result.persistent = false;
                    continue;
                }
                caps.decode = decode;
                index
            };
            let Some(engine) = id.engine() else { continue };
            for codec in Codec::LIVE {
                if engine.name(codec).is_none() {
                    continue;
                }
                match reference(codec).test(EncoderDevice { engine, index }) {
                    Some(true) => caps.encode |= 1 << codec as u32,
                    Some(false) => (),
                    None => result.persistent = false,
                }
            }
        }
        // A failed runtime installation should not become a permanent negative.
        let cpu = result.boards[&Id::CPU];
        result.persistent &= cpu.encode != 0;
        let result = Arc::new(result);
        result.save();
        *CURRENT.lock().unwrap() = Some(result.clone());
        result
    }

    pub fn report(&self, adapter: &Adapter, adapters: &[Adapter]) -> (u32, u32) {
        let caps = self.boards.get(&Id::gpu(adapter, adapters)).copied().unwrap_or_default();
        (caps.encode, caps.decode)
    }

    fn known(&self, id: Id, p: EncoderProbe) -> Option<bool> {
        if !self.boards.get(&id).is_some_and(|c| c.allows(p)) {
            return Some(false);
        }
        if (EncoderProbe { devices: u32::MAX, ..p }) == reference(p.codec) {
            return Some(true);
        }
        self.outputs.lock().unwrap().get(&output_key(id, p)).copied()
    }

    pub fn mask(&self, p: EncoderProbe) -> u32 {
        if !p.valid() {
            return 0;
        }
        self.boards.keys().fold(0, |mask, &id| match id.engine() {
            Some(e) if p.candidate(e) && self.known(id, p) != Some(false) => mask | e.bit(),
            _ => mask,
        })
    }

    fn verify(&self, id: Id, p: EncoderProbe, device: EncoderDevice) -> bool {
        if let Some(known) = self.known(id, p) {
            return known;
        }
        let _scan = SCAN.lock().unwrap();
        if let Some(known) = self.known(id, p) {
            return known;
        }
        let Some(ok) = p.test(device) else { return false };
        {
            let mut outputs = self.outputs.lock().unwrap();
            if outputs.len() >= LIMIT {
                outputs.pop_first();
            }
            outputs.insert(output_key(id, p), ok);
        }
        if CURRENT.lock().unwrap().as_deref().is_some_and(|current| std::ptr::eq(current, self)) {
            self.save();
        }
        ok
    }

    pub(super) fn select(&self, p: EncoderProbe, engine: Encoder, adapters: &[Adapter]) -> Option<EncoderDevice> {
        if engine == Encoder::Cpu {
            return self.verify(Id::CPU, p, EncoderDevice::CPU).then_some(EncoderDevice::CPU);
        }
        adapters.iter().find_map(|a| {
            let id = Id::gpu(a, adapters);
            if id.engine() != Some(engine) || self.known(id, p) == Some(false) {
                return None;
            }
            let (vendor, index, _) = gpu::codec_info(a.luid);
            let device = EncoderDevice { engine, index };
            (vendor == a.vendor && self.verify(id, p, device)).then_some(device)
        })
    }
}

#[cfg(test)]
impl Inventory {
    pub(crate) fn fixture_nvenc() -> Arc<Self> {
        let mut i = Self::empty(&[]);
        i.boards.insert(Id(0x10de, 41), Caps { encode: 3, decode: 15 });
        Arc::new(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(vendor: u32, key: u64) -> Adapter {
        Adapter { vendor, key, luid: key + 1, name: String::new() }
    }

    #[test]
    fn automatic_priority_depends_on_encoding_not_decoding() {
        let cards = [gpu(0x10de, 41), gpu(0x8086, 42)];
        let mut i = Inventory::empty(&cards);
        i.boards.insert(Id::CPU, Caps { encode: 7, decode: 0 });
        i.boards.insert(Id(0x10de, 41), Caps { encode: 3, decode: 15 });
        i.boards.insert(Id(0x8086, 42), Caps { encode: 7, decode: 15 });
        let preferred = |codec| Encoder::preferred(i.mask(reference(codec)));
        assert_eq!(preferred(Codec::Avc), Some(Encoder::Nvenc));
        assert_eq!(preferred(Codec::Hevc), Some(Encoder::Nvenc));
        assert_eq!(preferred(Codec::Vp9), Some(Encoder::Qsv));
        assert_eq!(preferred(Codec::Av1), None);
        let fallback = Encoder::Cpu.bit() | Encoder::Vcn.bit();
        assert_eq!(Encoder::preferred(fallback), Some(Encoder::Vcn));
        assert_eq!(Encoder::preferred(fallback | Encoder::Qsv.bit()), Some(Encoder::Qsv));
        assert_eq!(Encoder::preferred(0), None);
        // A second card from the same vendor has its own capabilities.
        i.boards.insert(Id(0x10de, 43), Caps { encode: 3, decode: 15 });
        assert_eq!(Encoder::preferred(i.mask(reference(Codec::Av1))), None);
        assert_eq!(i.report(&cards[0], &cards), (3, 15));
    }

    #[test]
    fn stable_keys_survive_reboot_and_reordering_but_not_replacement_or_corruption() {
        let mut cards = [gpu(0x10de, 41), gpu(0x8086, 42)];
        let i = Inventory::empty(&cards);
        let data = i.encode(&BTreeMap::new());
        cards.reverse();
        cards[0].luid = 900;
        cards[1].name = "Same board, updated description".to_string();
        assert!(i.matches(&cards));
        assert!(Inventory::decode(&cards, &data).is_some());
        assert!(Inventory::decode(&cards, &data.replace(" 0 0", " 1 0")).is_none());
        assert!(Inventory::decode(&cards, &data[..data.len() / 2]).is_none());
        assert!(Inventory::decode(&cards[..1], &data).is_none());
        cards[1].key = 77;
        assert!(!i.matches(&cards));
        assert!(Inventory::decode(&cards, &data).is_none());
        cards[0].key = 77;
        assert!(!Inventory::empty(&cards).persistent);
    }

    #[test]
    fn remember_first_use_results_without_polluting_other_outputs() {
        let mut i = Inventory::empty(&[]);
        i.boards.insert(Id::CPU, Caps { encode: 7, decode: 0 });
        let p = EncoderProbe { size: [3840, 2160], rate: Rate::FPS_120, ..reference(Codec::Hevc) };
        let normal = EncoderProbe { rate: Rate::FPS_60, ..p };
        let cache = i.encode(&BTreeMap::from([(output_key(Id::CPU, p), false), (output_key(Id::CPU, normal), true)]));
        let restored = Inventory::decode(&[], &cache).unwrap();
        assert_eq!(restored.mask(p), 0);
        assert!(!restored.verify(Id::CPU, p, EncoderDevice::CPU));
        assert!(restored.verify(Id::CPU, normal, EncoderDevice::CPU));
        for other in [
            EncoderProbe { rate: Rate::FPS_5994, ..p },
            EncoderProbe { codec: Codec::Avc, ..p },
            EncoderProbe { mbps: 50., ..p },
            EncoderProbe { size: [1920, 1080], ..p },
        ] {
            assert_eq!(restored.known(Id::CPU, other), None);
            assert_eq!(restored.mask(other), Encoder::Cpu.bit());
        }
        assert_eq!(restored.mask(EncoderProbe { size: [1, 2], ..p }), 0);
        assert_eq!(restored.mask(EncoderProbe { mbps: f64::NAN, ..p }), 0);
    }
}
