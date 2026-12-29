//! The clipboard of an RDP session. It only offers text to the desktop and ignores what is copied there.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ironrdp::{
    client::rdp::{CliprdrBackendFactory, RdpInputSender},
    cliprdr::{
        backend::{ClipboardMessage, CliprdrBackend},
        pdu::{
            ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
            FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
        },
    },
    core::impl_as_any,
};

use crate::session::Copied;

#[derive(Clone, Debug)]
pub struct Clipboard {
    sender: RdpInputSender,
    state: Arc<Mutex<State>>,
}

#[derive(Default, Debug)]
struct State {
    /// Whether the desktop answered the first offer. It has to before it gets another one.
    ready: bool,
    /// Whether the desktop wants the line breaks of Windows.
    crlf: bool,
    copied: Option<Copied>,
}

impl Clipboard {
    pub fn new(sender: RdpInputSender) -> Self {
        Self { sender, state: Arc::default() }
    }

    /// Replaces the text. The desktop hears about it now, or once its clipboard is ready.
    pub fn set(&self, copied: Copied) {
        let mut state = self.state();
        state.copied = Some(copied);
        if state.ready {
            self.offer();
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the desktop that there is text. It asks for the text itself when a program pastes.
    fn offer(&self) {
        self.send(ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
    }

    fn send(&self, message: ClipboardMessage) {
        let _ = self.sender.send_clipboard(message); // fails if the session is over
    }
}

impl CliprdrBackendFactory for Clipboard {
    /// Called for every connection. GNOME needs more than one to open a session.
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        let mut state = self.state();
        (state.ready, state.crlf) = (false, false);
        Box::new(self.clone())
    }
}

impl_as_any!(Clipboard);

impl CliprdrBackend for Clipboard {
    fn temporary_directory(&self) -> &'static str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA // only to see whether the desktop has it too
    }

    /// Windows needs its own line breaks and GNOME converts them. xrdp and KDE do not, so programs would see two of them.
    /// Nothing tells what the desktop is, but only the first two can lock the clipboard.
    fn on_process_negotiated_capabilities(&mut self, both: ClipboardGeneralCapabilityFlags) {
        self.state().crlf = both.contains(ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA);
    }

    /// The desktop waits for a first offer, even if there is nothing to offer.
    fn on_request_format_list(&mut self) {
        self.send(ClipboardMessage::SendInitiateCopy(vec![]));
    }

    fn on_format_list_response(&mut self, ok: bool) {
        let mut state = self.state();
        if !state.ready {
            state.ready = true;
            if state.copied.is_some() {
                self.offer();
            }
        } else if ok {
            state.copied.iter().for_each(Copied::progress);
        } else {
            state.copied = None;
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let state = self.state();
        let copied = state.copied.as_ref().filter(|_| request.format == ClipboardFormatId::CF_UNICODETEXT);
        let line_break = if state.crlf { "\r\n" } else { "\n" };
        self.send(ClipboardMessage::SendFormatData(copied.map_or_else(FormatDataResponse::new_error, |copied| {
            FormatDataResponse::new_unicode_string(&copied.text.replace('\n', line_break))
        })));
        copied.into_iter().for_each(Copied::progress);
    }

    fn on_ready(&mut self) {}
    fn on_remote_copy(&mut self, _: &[ClipboardFormat]) {}
    fn on_format_data_response(&mut self, _: FormatDataResponse<'_>) {}
    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}
