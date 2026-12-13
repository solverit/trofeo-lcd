//! Shared display policy. Reconnect jobs only own the device key, never a frame.
use crate::{
    hid_lcd::HidLcd, Framebuffer, LcdError, LyLcd, Resolution, Result, Rotation, TROFEO_VISION_9_16,
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Skipped,
    Disconnected,
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    hid: bool,
    id: String,
    resolution: Resolution,
}

enum Device {
    Ly(LyLcd),
    Hid(HidLcd),
}

impl Device {
    fn open(rotation: Option<u32>, target: Option<&Key>) -> Result<Self> {
        if let Some(key) = target {
            if key.id.is_empty() {
                return Err(LcdError::NotFound);
            }
            if key.hid {
                return HidLcd::open_matching(rotation, Some(&key.id)).map(Self::Hid);
            }
        }
        match LyLcd::open_matching(target.map(|k| k.id.as_str())) {
            Ok(lcd) => {
                lcd.handshake()?;
                Ok(Self::Ly(lcd))
            }
            Err(LcdError::NotFound) if target.is_none() => HidLcd::open(rotation).map(Self::Hid),
            Err(e) => Err(e),
        }
    }
    fn key(&self) -> Key {
        match self {
            Self::Hid(d) => Key {
                hid: true,
                id: d.identity.clone(),
                resolution: d.resolution(),
            },
            Self::Ly(d) => Key {
                hid: false,
                id: d.identity.clone(),
                resolution: TROFEO_VISION_9_16,
            },
        }
    }
}

struct Link<T> {
    connected: Option<T>,
    retry_at: Instant,
    opening: Option<std::thread::JoinHandle<Result<T>>>,
}
impl<T: Send + 'static> Link<T> {
    fn new(device: T) -> Self {
        Self {
            connected: Some(device),
            retry_at: Instant::now(),
            opening: None,
        }
    }
    fn step(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Result<T> + Send + 'static,
        send: impl FnOnce(&T) -> Result<()>,
    ) -> Result<Delivery> {
        if self.connected.is_none() {
            if let Some(job) = self.opening.as_ref() {
                if !job.is_finished() {
                    return Ok(Delivery::Disconnected);
                }
                let result = self.opening.take().unwrap().join();
                if let Ok(Ok(device)) = result {
                    self.connected = Some(device);
                    eprintln!("LCD reconnected");
                } else {
                    self.retry_at = now + Duration::from_secs(1);
                }
            } else if now >= self.retry_at {
                self.opening = Some(
                    std::thread::Builder::new()
                        .name("lcd-reconnect".into())
                        .spawn(open)
                        .map_err(|e| LcdError::Reconnect(e.to_string()))?,
                );
            }
        }
        let Some(device) = self.connected.as_ref() else {
            return Ok(Delivery::Disconnected);
        };
        match send(device) {
            Ok(()) => Ok(Delivery::Sent),
            Err(e @ LcdError::FrameTooLarge(_)) => {
                eprintln!("Skipping frame: {e}");
                Ok(Delivery::Skipped)
            }
            Err(e @ (LcdError::Usb(_) | LcdError::ShortTransfer { .. } | LcdError::Hid(_))) => {
                self.connected = None;
                self.retry_at = now + Duration::from_secs(1);
                eprintln!("LCD disconnected: {e}. Waiting for the original panel.");
                Ok(Delivery::Disconnected)
            }
            Err(e) => Err(e),
        }
    }
}

pub struct Screen {
    link: Link<Device>,
    target: std::sync::Arc<Key>,
    hid_rotation: Option<u32>,
}
impl Screen {
    pub fn open(hid_rotation: Option<u32>) -> Result<Self> {
        let device = Device::open(hid_rotation, None)?;
        Ok(Self {
            target: std::sync::Arc::new(device.key()),
            link: Link::new(device),
            hid_rotation,
        })
    }
    pub fn resolution(&self) -> Resolution {
        self.target.resolution
    }
    pub fn needs_refresh(&self) -> bool {
        self.target.hid || self.link.connected.is_none()
    }
    pub fn present(
        &mut self,
        fb: &Framebuffer,
        quality: u8,
        rotation: Rotation,
    ) -> Result<Delivery> {
        let key = self.target.clone();
        let hid_rotation = self.hid_rotation;
        self.link.step(
            Instant::now(),
            move || {
                let device = Device::open(hid_rotation, Some(&key))?;
                if device.key() != *key {
                    return Err(LcdError::NotFound);
                }
                Ok(device)
            },
            |d| match d {
                Device::Ly(lcd) => lcd.send_framebuffer(fb, quality, rotation),
                Device::Hid(lcd) => lcd.send_framebuffer(fb, quality, rotation),
            },
        )
    }
}

#[test]
fn reconnect_uses_current_frame_and_reports_skips() {
    let mut link = Link::new(1);
    let at = Instant::now();
    assert_eq!(
        link.step(at, || panic!(), |_| Err(LcdError::FrameTooLarge(1)))
            .unwrap(),
        Delivery::Skipped
    );
    assert_eq!(
        link.step(at, || panic!(), |_| Err(LcdError::Hid("lost".into())))
            .unwrap(),
        Delivery::Disconnected
    );
    assert_eq!(
        link.step(at, || panic!(), |_| panic!()).unwrap(),
        Delivery::Disconnected
    );
    for (i, result) in [Err(LcdError::NotFound), Ok(2)].into_iter().enumerate() {
        let now = at + Duration::from_secs((i + 1) as u64);
        assert_eq!(
            link.step(now, move || result, |_| panic!()).unwrap(),
            Delivery::Disconnected
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !link.opening.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let outcome = link
            .step(
                now,
                || panic!(),
                |d| {
                    assert_eq!(*d, 2);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(
            outcome,
            if i == 0 {
                Delivery::Disconnected
            } else {
                Delivery::Sent
            }
        );
    }
}
