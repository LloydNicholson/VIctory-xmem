//! A call of the title's sent to a function of ours (diagnostics): the
//! 5-byte `call rel32` at a known place goes to a stub near the title's code
//! (`mov rax, hook ; jmp rax`), and the hook calls the function the title
//! called. The bytes around the call, its target among them, are compared
//! first and left alone, said so, if they differ.

/// A `call rel32` of the title's, found by the bytes around it.
#[derive(Debug)]
pub struct CallSite {
    /// Image offset of the bytes compared.
    pub window: usize,
    /// The bytes there, the call among them.
    pub bytes: &'static [u8],
    /// Where the call's `e8` is in [`bytes`](Self::bytes).
    pub call: usize,
    /// Image offset the call goes to.
    pub target: usize,
    pub what: &'static str,
}

/// The allocator's resize of an owner's ranges (`+0xbc0380`: frees the
/// owner's range and takes a new one, each under the allocator's lock but
/// not both under one), called from the job at `+0x82c960` after it let go
/// of the object's own lock (issue #57; `victory_gpu::list_watch`).
/// `mov rcx, rbx ; mov r8, rsi ; call +0xbc0380`.
pub const RESIZE: CallSite = CallSite {
    window: 0x82cd3b,
    bytes: &[
        0x48, 0x89, 0xd9, // mov rcx, rbx
        0x49, 0x89, 0xf0, // mov r8, rsi
        0xe8, 0x3a, 0x36, 0x39, 0x00, // call +0xbc0380
    ],
    call: 6,
    target: 0xbc0380,
    what: "the allocator's resize of an owner's ranges",
};

impl CallSite {
    /// Where the call in [`bytes`](Self::bytes) goes, as an image offset.
    pub fn goes_to(&self) -> Option<usize> {
        let rel = i32::from_le_bytes(
            self.bytes
                .get(self.call + 1..self.call + 5)?
                .try_into()
                .ok()?,
        );
        (self.bytes.get(self.call) == Some(&0xe8))
            .then(|| (self.window as i64 + self.call as i64 + 5 + i64::from(rel)) as usize)
    }
}

/// Sends the call at `site` in the image of `size` bytes at `base` to `hook`;
/// what became of it, said in the log too.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; `hook` is a
/// function with the arguments and result of the one called, alive as long
/// as the image runs.
#[cfg(windows)]
pub unsafe fn apply(
    base: usize,
    size: usize,
    site: &CallSite,
    hook: usize,
) -> crate::descriptor_sites::Hooked {
    use crate::descriptor_sites::{Hooked, place_for, write_code};
    let done = (|| {
        if site
            .window
            .checked_add(site.bytes.len())
            .is_none_or(|end| end > size)
        {
            return Hooked::Failed("outside the image");
        }
        if site.goes_to() != Some(site.target) {
            return Hooked::Failed("the site's own bytes do not call its target");
        }
        let window = base + site.window;
        // SAFETY: inside the mapped image (checked above).
        let there = unsafe { std::slice::from_raw_parts(window as *const u8, site.bytes.len()) };
        if there != site.bytes {
            return Hooked::Differs;
        }
        let at = window + site.call;
        let mut body = vec![0x48, 0xb8]; // mov rax, hook
        body.extend((hook as u64).to_le_bytes());
        body.extend([0xff, 0xe0]); // jmp rax
        let mut room = None;
        let Some(to) = place_for(at, &body, &mut room) else {
            return Hooked::Failed("no room for code near the title's");
        };
        let Some(mut call) = crate::console_insn::jump(at, to) else {
            return Hooked::Failed("out of reach");
        };
        call[0] = 0xe8;
        // SAFETY: the title's call, which nothing runs yet.
        if !unsafe { write_code(at, &call, 5) } {
            return Hooked::Failed("Windows would not make it writable");
        }
        Hooked::Done
    })();
    let offset = format_args!("{:#x}", site.window + site.call);
    match done {
        Hooked::Done => tracing::info!(site = %offset, what = site.what, "call hook: sent to ours"),
        Hooked::Differs => {
            tracing::warn!(site = %offset, what = site.what, "call hook: not patched, the title's bytes there are not the ones expected (another build?)")
        }
        Hooked::Failed(why) => {
            tracing::warn!(site = %offset, what = site.what, why, "call hook: not patched")
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_resize_call_goes_to_the_resize() {
        assert_eq!(RESIZE.goes_to(), Some(RESIZE.target));
        assert_eq!(RESIZE.window + RESIZE.call, 0x82cd41);
    }
}
