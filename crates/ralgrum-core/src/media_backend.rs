use std::{any::Any, fmt, sync::Arc};

use tokio_util::sync::CancellationToken;

use crate::media_source::{
    BackendFormat, BackendFuture, BackendSource, MediaRequest, MediaResolveOutcome,
};

trait MediaCredentialsInner: Send + Sync + fmt::Debug {
    fn as_any(&self) -> &dyn Any;
    fn eq_inner(&self, other: &dyn Any) -> bool;
}

#[derive(Debug)]
struct TypedMediaCredentials<T>(T);

impl<T> MediaCredentialsInner for TypedMediaCredentials<T>
where
    T: Send + Sync + Eq + fmt::Debug + 'static,
{
    fn as_any(&self) -> &dyn Any {
        &self.0
    }

    fn eq_inner(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<T>().is_some_and(|rhs| &self.0 == rhs)
    }
}

/// Opaque handle carrying media backend credentials across crate boundaries
/// without exposing backend-specific types outside the backend facade.
#[derive(Clone)]
pub struct MediaCredentials(Arc<dyn MediaCredentialsInner>);

impl MediaCredentials {
    pub fn new<T>(inner: T) -> Self
    where
        T: Send + Sync + Eq + fmt::Debug + 'static,
    {
        Self(Arc::new(TypedMediaCredentials(inner)))
    }

    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.0.as_any().downcast_ref::<T>()
    }
}

impl PartialEq for MediaCredentials {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_inner(other.0.as_any())
    }
}

impl Eq for MediaCredentials {}

impl fmt::Debug for MediaCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MediaCredentials")
            .finish_non_exhaustive()
    }
}

pub trait MediaBackendOps: Send + Sync {
    fn resolve<'a>(
        &'a self,
        request: MediaRequest,
        credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendSource>>;

    fn probe<'a>(
        &'a self,
        request: MediaRequest,
        credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendFormat>>;
}

/// Fallback media backend used when no concrete backend implementation is
/// wired into the resolver (for example, stub builds or isolated unit tests).
#[derive(Clone, Default)]
pub struct UnavailableMediaBackend;

impl MediaBackendOps for UnavailableMediaBackend {
    fn resolve<'a>(
        &'a self,
        _request: MediaRequest,
        _credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendSource>> {
        let cancelled = cancellation.is_cancelled();
        Box::pin(async move {
            if cancelled {
                MediaResolveOutcome::Cancelled
            } else {
                MediaResolveOutcome::Unavailable
            }
        })
    }

    fn probe<'a>(
        &'a self,
        _request: MediaRequest,
        _credentials: &'a MediaCredentials,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, MediaResolveOutcome<BackendFormat>> {
        let cancelled = cancellation.is_cancelled();
        Box::pin(async move {
            if cancelled {
                MediaResolveOutcome::Cancelled
            } else {
                MediaResolveOutcome::Unavailable
            }
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TestMediaCredentialsFixture;

#[cfg(any(test, feature = "test-support"))]
pub fn test_media_credentials() -> MediaCredentials {
    MediaCredentials::new(TestMediaCredentialsFixture)
}
