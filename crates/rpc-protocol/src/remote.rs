//! What a contract that works over a connection needs on both sides: the stub of the
//! client and the dispatcher of the server. [`remote_service!`] writes both from one
//! list of the methods.
//!
//! The contract crates cannot hold this code: they depend only on the core, and it
//! needs the types of the protocol. So it is here, see `plans/contracts.md`.

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Method, Subscribed, WireError, code};

/// The connection, as a stub sees it. `rpc-client` implements it.
#[async_trait]
pub trait Caller: Send + Sync + 'static {
    async fn call<M: Method + 'static>(&self, params: M) -> Result<M::Output, M::Error>;

    /// A subscription without a position: after a lost connection it starts again,
    /// and the first item says everything that the subscriber has to know.
    async fn follow<M, T>(&self, params: M) -> Result<BoxStream<'static, T>, M::Error>
    where
        M: Method<Output = Subscribed> + Clone + Sync + 'static,
        T: DeserializeOwned + Send + 'static;
}

/// A Service of the server, as if it were in this process.
pub struct Remote<C>(pub C);

/// What the server does with a request for a Service.
pub enum Served {
    Reply(Result<Value, WireError>),
    Stream(BoxStream<'static, Value>),
    /// The Service has no method with this name.
    Unknown,
}

/// Reads the parameters of a method.
pub fn params<M: Method>(params: Value) -> Result<M, WireError> {
    // Without the text of the error: it could quote something secret.
    serde_json::from_value(params).map_err(|_| {
        let message = format!("the parameters do not fit to `{}`", M::NAME);
        WireError::new(code::INVALID_PARAMS, message)
    })
}

/// Writes the structs of the parameters, the dispatcher `serve` and the stub
/// [`Remote`] for a contract.
///
/// A `call` returns one value. A `stream` returns the items of a subscription that has
/// no position.
#[macro_export]
macro_rules! remote_service {
    (
        $service:path, $contract:path, $error:ty;
        $(call $name:literal $type:ident => $method:ident($($arg:ident: $of:ty),*) -> $output:ty;)*
        $(stream $sname:literal $stype:ident => $smethod:ident($($sarg:ident: $sof:ty),*) -> $item:ty;)*
    ) => {
        $(
            #[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
            pub struct $type {
                $(pub $arg: $of,)*
            }

            impl $crate::Method for $type {
                const SERVICE: &'static str = $service;
                const NAME: &'static str = $name;
                type Output = $output;
                type Error = $error;
            }
        )*
        $(
            #[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
            pub struct $stype {
                $(pub $sarg: $sof,)*
            }

            impl $crate::Method for $stype {
                const SERVICE: &'static str = $service;
                const NAME: &'static str = $sname;
                type Output = $crate::Subscribed;
                type Error = $error;
            }
        )*

        /// Calls the method that a request names.
        pub async fn serve(
            to: &dyn $contract,
            method: &str,
            params: serde_json::Value,
        ) -> $crate::Served {
            use futures_util::StreamExt as _;
            match method {
                $($name => {
                    let $type { $($arg,)* } = match $crate::params::<$type>(params) {
                        Ok(params) => params,
                        Err(error) => return $crate::Served::Reply(Err(error)),
                    };
                    let result = to.$method($($arg),*).await;
                    $crate::Served::Reply(match result {
                        Ok(output) => serde_json::to_value(output).map_err(|error| {
                            $crate::WireError::new("internal", error.to_string())
                        }),
                        Err(error) => Err($crate::WireError::from_error(&error)),
                    })
                })*
                $($sname => {
                    let $stype { $($sarg,)* } = match $crate::params::<$stype>(params) {
                        Ok(params) => params,
                        Err(error) => return $crate::Served::Reply(Err(error)),
                    };
                    match to.$smethod($($sarg),*).await {
                        Ok(items) => {
                            let json = |item| serde_json::to_value(item).unwrap_or_default();
                            $crate::Served::Stream(items.map(json).boxed())
                        }
                        Err(error) => {
                            $crate::Served::Reply(Err($crate::WireError::from_error(&error)))
                        }
                    }
                })*
                _ => $crate::Served::Unknown,
            }
        }

        #[async_trait::async_trait]
        impl<C: $crate::Caller> $contract for $crate::Remote<C> {
            $(
                async fn $method(&self, $($arg: $of),*) -> Result<$output, $error> {
                    self.0.call($type { $($arg,)* }).await
                }
            )*
            $(
                async fn $smethod(
                    &self,
                    $($sarg: $sof),*
                ) -> Result<futures_util::stream::BoxStream<'static, $item>, $error> {
                    self.0.follow($stype { $($sarg,)* }).await
                }
            )*
        }

        #[cfg(test)]
        #[test]
        fn the_names_begin_with_the_service() {
            for name in [$($name,)* $($sname,)*] {
                assert_eq!(name.rsplit_once('.').unwrap().0, $service);
            }
        }
    };
}
