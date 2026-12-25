use koe_client_providers::{
    ProviderEvent, ProviderLane, ProviderPool, ProviderRequest, WakeupSignal,
};

pub(super) enum LazyProviderPool {
    Unstarted(WakeupSignal),
    Started(ProviderPool),
}

impl LazyProviderPool {
    pub(super) fn new(wakeup: WakeupSignal) -> Self {
        Self::Unstarted(wakeup)
    }

    fn ensure_started(&mut self) -> Result<&mut ProviderPool, String> {
        if let Self::Unstarted(wakeup) = self {
            let pool = ProviderPool::with_wakeup(wakeup.clone())?;
            *self = Self::Started(pool);
        }
        match self {
            Self::Started(pool) => Ok(pool),
            Self::Unstarted(_) => unreachable!(),
        }
    }

    pub(super) fn has_pending_events(&self) -> bool {
        match self {
            Self::Unstarted(_) => false,
            Self::Started(pool) => pool.has_pending_events(),
        }
    }

    pub(super) fn submit(
        &mut self,
        lane: ProviderLane,
        request: ProviderRequest,
    ) -> Result<(), String> {
        self.ensure_started()?.submit(lane, request)
    }

    pub(super) fn cancel(&mut self, lane: ProviderLane, operation_id: u64) {
        if let Self::Started(pool) = self {
            pool.cancel(lane, operation_id);
        }
    }

    pub(super) fn cancel_audio(&mut self) -> Result<(), String> {
        match self {
            Self::Unstarted(_) => Ok(()),
            Self::Started(pool) => pool.cancel_audio(),
        }
    }

    pub(super) fn poll(&mut self) -> Vec<ProviderEvent> {
        match self {
            Self::Unstarted(_) => Vec::new(),
            Self::Started(pool) => pool.poll(),
        }
    }
}
