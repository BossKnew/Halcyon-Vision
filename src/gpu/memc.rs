use super::{Device, Gpu, Texture, last_error, status};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
    time::Instant,
};
use windows::Win32::Foundation::HANDLE;

unsafe extern "C" {
    fn hal_memc_create(device: *mut c_void, width: u32, height: u32) -> *mut c_void;
    fn hal_memc_destroy(ctx: *mut c_void);
    fn hal_memc_submit(
        ctx: *mut c_void,
        previous: u32,
        current: u32,
        reuse: u32,
        fraction: f32,
        output: *mut u32,
    ) -> i32;
    fn hal_memc_event(ctx: *mut c_void) -> HANDLE;
    fn hal_memc_complete(ctx: *mut c_void, ms: *mut f64) -> i32;
}

pub(crate) struct Memc {
    handle: NonNull<c_void>,
    device: Rc<Device>,
    // A slot number alone can refer to a different frame after a seek or a cut.
    last: RefCell<Weak<Texture>>,
    pending: RefCell<Option<(Texture, Instant)>>,
    pub gpu_ms: Cell<f64>,
}

impl Gpu {
    pub fn load_memc(&self, [width, height]: [u32; 2]) -> Result<Memc, String> {
        let handle = NonNull::new(unsafe { hal_memc_create(self.handle(), width, height) }).ok_or_else(last_error)?;
        Ok(Memc {
            handle,
            device: self.0.clone(),
            last: RefCell::default(),
            pending: RefCell::default(),
            gpu_ms: Cell::default(),
        })
    }
}

impl Memc {
    pub fn submit(&self, previous: &Rc<Texture>, current: &Rc<Texture>, fraction: f32) -> Result<bool, String> {
        if self.pending.borrow().is_some() {
            return Ok(false);
        }
        let reuse = self.last.borrow().ptr_eq(&Rc::downgrade(previous));
        let started = Instant::now();
        let mut slot = 0;
        if !status(unsafe {
            hal_memc_submit(self.handle.as_ptr(), previous.slot, current.slot, reuse.into(), fraction, &mut slot)
        })? {
            return Ok(false);
        }
        self.last.replace(Rc::downgrade(current));
        self.pending.replace(Some((Texture { slot, device: self.device.clone() }, started)));
        Ok(true)
    }

    pub fn ready_event(&self) -> Option<HANDLE> {
        self.pending.borrow().as_ref()?;
        let event = unsafe { hal_memc_event(self.handle.as_ptr()) };
        (!event.is_invalid()).then_some(event)
    }

    pub fn collect(&self) -> Result<Option<(Texture, f64)>, String> {
        let mut pending = self.pending.borrow_mut();
        if pending.is_none() {
            return Ok(None);
        }
        let mut ms = 0.0;
        if !status(unsafe { hal_memc_complete(self.handle.as_ptr(), &mut ms) })? {
            return Ok(None);
        }
        self.gpu_ms.set(ms);
        let (image, start) = pending.take().unwrap();
        Ok(Some((image, start.elapsed().as_secs_f64() * 1000.0)))
    }

    pub fn discard(&self) {
        // The slot remains fenced on the device after the CPU drops it.
        self.pending.take();
    }

    pub fn reset_history(&self) {
        self.discard();
        self.last.take();
    }
}

impl Drop for Memc {
    fn drop(&mut self) {
        unsafe {
            hal_memc_destroy(self.handle.as_ptr());
        }
    }
}
