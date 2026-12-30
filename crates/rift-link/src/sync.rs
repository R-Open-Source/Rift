//! Compatibility transport for paired standalone RiftServer devices.
use crate::{
    Link,
    protocol::{Reply, Request},
};
use anyhow::{Result, bail};
use rift_core::ProfileStore;
pub use rift_library::{Prefer, Review, SyncResult};

impl Link {
    pub fn needs_sync(&self, store: &ProfileStore) -> bool {
        rift_library::needs_sync(
            store,
            self.device.id().to_string(),
            self.directory().revision,
        )
    }
    pub async fn sync(
        &self,
        store: &ProfileStore,
        resolution: Option<(Review, Prefer)>,
    ) -> Result<SyncResult> {
        let Reply::Document { revision, envelope } = self.rpc(Request::Get).await? else {
            bail!("未获取到云端连接库")
        };
        let (result, upload) = rift_library::prepare(
            rift_library::SyncInput::profiles(store),
            self.device.id().to_string(),
            &self.device.group,
            |v| format!("rift/1/{}/library/{v}", self.device.server.id),
            revision,
            envelope,
            resolution,
        )?;
        if let Some(envelope) = upload {
            match self
                .rpc(Request::Put {
                    base: revision,
                    envelope,
                })
                .await?
            {
                Reply::Saved { revision: v } if v == revision + 1 => {}
                Reply::Conflict => bail!("另一台设备刚更新了连接库，请重新同步"),
                _ => bail!("云端未确认同步结果"),
            }
            self.refresh();
        }
        Ok(result)
    }
}
