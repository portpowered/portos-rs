use super::{CLOSE_CYCLE, CLOSE_FORBIDDEN, CLOSE_REPLACED, CLOSE_RETRY, CLOSE_UNAUTHORIZED};

#[derive(Clone, Copy)]
pub(super) enum Close {
    Peer(Option<u16>),
    TransportEnded,
    LocalReportEnded,
}

impl Close {
    pub(super) fn code(self) -> Option<u16> {
        match self {
            Self::Peer(code) => code,
            Self::TransportEnded | Self::LocalReportEnded => None,
        }
    }

    /// Only protocol codes determine these labels. Peer reason text stays off the trace.
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Peer(Some(CLOSE_CYCLE)) => "server_cycle",
            Self::Peer(Some(CLOSE_UNAUTHORIZED)) => "server_unauthorized",
            Self::Peer(Some(CLOSE_FORBIDDEN)) => "server_forbidden",
            Self::Peer(Some(CLOSE_REPLACED)) => "server_replaced",
            Self::Peer(Some(CLOSE_RETRY)) => "server_retry",
            Self::Peer(_) => "server_other_close",
            Self::TransportEnded => "transport_ended",
            Self::LocalReportEnded => "local_report_ended",
        }
    }
}
