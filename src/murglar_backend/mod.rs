include!(concat!(env!("OUT_DIR"), "/murglar_backend_selector.rs"));
mod types;

use std::sync::Arc;

use ralgrum_core::{
    media_backend::MediaBackendOps,
    media_source::{
        BackendFormat, BackendFuture, BackendSource, MediaRequest, MediaResolveOutcome,
    },
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
pub(crate) use implementation::DeviceIdentityError;
pub(crate) use implementation::MurglarClient;
#[cfg(test)]
pub(crate) use implementation::test_device_identity;
pub(crate) use implementation::{DeviceIdentity, DeviceIdentityStatus, load_current_user};
pub(crate) use ralgrum_core::media_backend::MediaCredentials;
pub(crate) use types::{
    AccessToken, AccountError, AccountExtras, AccountProfile, PaymentPlan, PaymentPlans,
    ReferralStats,
};
#[cfg(any(ralgrum_private_backend, test))]
#[allow(unused_imports)]
pub(crate) use types::{PassStatus, PaymentAmount, PaymentMerchant, ValidationError};

pub(crate) fn media_credentials(
    identity: &DeviceIdentity,
    token: &str,
) -> Option<MediaCredentials> {
    implementation::media_credentials(identity, token).map(MediaCredentials::new)
}

#[cfg(test)]
pub(crate) fn test_media_credentials() -> MediaCredentials {
    MediaCredentials::new(implementation::test_media_credentials())
}

struct MurglarMediaBackend(implementation::MediaBackend);

impl MediaBackendOps for MurglarMediaBackend {
    fn resolve<'a>(
        &'a self,
        request: MediaRequest,
        credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendSource>> {
        Box::pin(async move {
            let Some(credentials) = credentials.downcast_ref::<implementation::MediaCredentials>()
            else {
                return MediaResolveOutcome::Unavailable;
            };
            self.0.resolve(request, credentials, cancellation).await
        })
    }

    fn probe<'a>(
        &'a self,
        request: MediaRequest,
        credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendFormat>> {
        Box::pin(async move {
            let Some(credentials) = credentials.downcast_ref::<implementation::MediaCredentials>()
            else {
                return MediaResolveOutcome::Unavailable;
            };
            self.0.probe(request, credentials, cancellation).await
        })
    }
}

pub(crate) fn default_media_backend() -> Arc<dyn MediaBackendOps> {
    Arc::new(MurglarMediaBackend(implementation::MediaBackend::new(
        ralgrum_core::http_client::shared_https_client(),
    )))
}

#[cfg(test)]
mod privacy_tests;
