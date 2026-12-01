use anyhow::Result;

pub trait LoginItem: Send + Sync {
    fn is_registered(&self) -> Result<bool>;

    fn register(&self) -> Result<()>;

    fn unregister(&self) -> Result<()>;
}
