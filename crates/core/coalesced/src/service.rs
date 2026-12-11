use std::{
    any::Any,
    collections::HashMap,
    fmt::Debug,
    future::Future,
    hash::Hash,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::sync::watch::{Receiver, channel as watch_channel};

#[cfg(feature = "cache")]
use lru::LruCache;

#[cfg(feature = "queue")]
use indexmap::IndexMap;

#[cfg(feature = "queue")]
use tokio::sync::Notify;

use crate::{CoalescionServiceConfig, Error};

type ValueReceiver = Receiver<Option<Result<Arc<dyn Any + Send + Sync>, Error>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    fn new(f: F) -> Self {
        Self(Some(f))
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::type_complexity)]
/// # Coalescion service
///
/// See module description for example usage.
pub struct CoalescionService<Id: Hash + Clone + Eq> {
    config: Arc<CoalescionServiceConfig>,
    watchers: Arc<Mutex<HashMap<Id, ValueReceiver>>>,
    #[cfg(feature = "queue")]
    queue: Arc<Mutex<IndexMap<Id, ValueReceiver>>>,
    #[cfg(feature = "queue")]
    queue_changed: Arc<Notify>,
    #[cfg(feature = "cache")]
    cache: Option<Arc<tokio::sync::Mutex<LruCache<Id, Arc<dyn Any + Send + Sync>>>>>,
}

impl<Id: Hash + Clone + Eq> CoalescionService<Id> {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn from_config(config: CoalescionServiceConfig) -> Self {
        Self {
            config: Arc::new(config),
            watchers: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(feature = "queue")]
            queue: Arc::new(Mutex::new(IndexMap::new())),
            #[cfg(feature = "queue")]
            queue_changed: Arc::new(Notify::new()),
            #[cfg(feature = "cache")]
            cache: None,
        }
    }

    #[cfg(feature = "cache")]
    pub fn from_cache(
        config: CoalescionServiceConfig,
        cache: LruCache<Id, Arc<dyn Any + Send + Sync>>,
    ) -> Self {
        Self {
            cache: Some(Arc::new(tokio::sync::Mutex::new(cache))),
            ..Self::from_config(config)
        }
    }

    async fn wait_for<Value: Any + Send + Sync>(
        &self,
        mut receiver: ValueReceiver,
    ) -> Result<Arc<Value>, Error> {
        receiver
            .wait_for(|v| v.is_some())
            .await
            .map_err(|_| Error::RecvError)
            .and_then(|r| r.clone().unwrap())
            .and_then(|arc| Arc::downcast(arc).map_err(|_| Error::DowncastError))
    }

    async fn insert_and_execute<
        Value: Send + Sync + 'static,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Value>,
    >(
        &self,
        id: Id,
        func: F,
    ) -> Result<Arc<Value>, Error> {
        let (send, recv) = watch_channel(None);

        lock(&self.watchers).insert(id.clone(), recv.clone());

        let _guard = OnDrop::new(|| {
            let mut watchers = lock(&self.watchers);

            if watchers.get(&id).is_some_and(|r| r.same_channel(&recv)) {
                watchers.remove(&id);

                #[cfg(feature = "queue")]
                self.queue_changed.notify_waiters();
            }
        });

        let value = Ok(Arc::new(func().await));

        send.send_modify(|opt| {
            opt.replace(value.clone().map(|v| v as Arc<dyn Any + Send + Sync>));
        });

        #[cfg(feature = "cache")]
        if let Some(cache) = self.cache.as_ref() {
            if let Ok(value) = &value {
                cache.lock().await.push(id.clone(), value.clone());
            }
        };

        value
    }

    /// Coalesces an function, the actual function may not run if one with the same id is already running,
    /// queued to be ran, or cached, the id should be globally unique for this specific action.
    pub async fn execute<
        Value: Send + Sync + 'static,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Value>,
    >(
        &self,
        id: Id,
        func: F,
    ) -> Result<Arc<Value>, Error> {
        #[cfg(feature = "cache")]
        if let Some(cache) = self.cache.as_ref() {
            if let Some(value) = cache.lock().await.get(&id) {
                return Arc::downcast::<Value>(value.clone()).map_err(|_| Error::DowncastError);
            }
        };

        let (receiver, length) = {
            let watchers = lock(&self.watchers);

            (watchers.get(&id).cloned(), watchers.len())
        };

        if let Some(receiver) = receiver {
            self.wait_for(receiver).await
        } else {
            match self.config.max_concurrent {
                Some(max_concurrent) if length >= max_concurrent => {
                    #[cfg(feature = "queue")]
                    if self.config.queue_requests {
                        let (receiver, length) = {
                            let queue = lock(&self.queue);

                            (queue.get(&id).cloned(), queue.len())
                        };

                        if let Some(receiver) = receiver {
                            return self.wait_for(receiver).await;
                        } else {
                            if self
                                .config
                                .max_queue
                                .is_some_and(|max_queue| length >= max_queue)
                            {
                                return Err(Error::MaxQueue);
                            };

                            let (send, recv) = watch_channel(None);

                            lock(&self.queue).insert(id.clone(), recv.clone());

                            let queue_guard = OnDrop::new(|| {
                                let mut queue = lock(&self.queue);

                                if queue.get(&id).is_some_and(|r| r.same_channel(&recv)) {
                                    queue.shift_remove(&id);
                                    self.queue_changed.notify_waiters();
                                }
                            });

                            loop {
                                // enable before checking so a wakeup isn't missed
                                let notified = self.queue_changed.notified();
                                tokio::pin!(notified);
                                notified.as_mut().enable();

                                let length = lock(&self.watchers).len();

                                if length < max_concurrent {
                                    let first_key = lock(&self.queue).first().map(|v| v.0).cloned();

                                    if first_key.as_ref() == Some(&id) {
                                        drop(queue_guard);

                                        let response = self.insert_and_execute(id, func).await;

                                        send.send_modify(|opt| {
                                            opt.replace(
                                                response
                                                    .clone()
                                                    .map(|v| v as Arc<dyn Any + Send + Sync>),
                                            );
                                        });

                                        return response;
                                    }
                                }

                                notified.await;
                            }
                        }
                    } else {
                        Err(Error::MaxConcurrent)
                    }

                    #[cfg(not(feature = "queue"))]
                    Err(Error::MaxConcurrent)
                }
                _ => self.insert_and_execute(id, func).await,
            }
        }
    }

    /// Fetches the amount of currently running tasks
    pub async fn current_task_count(&self) -> usize {
        lock(&self.watchers).len()
    }

    #[cfg(feature = "queue")]
    /// Fetches the current length of the queue
    pub async fn current_queue_len(&self) -> usize {
        lock(&self.queue).len()
    }
}

impl<Id: Hash + Clone + Eq> Default for CoalescionService<Id> {
    fn default() -> Self {
        Self::from_config(CoalescionServiceConfig::default())
    }
}
