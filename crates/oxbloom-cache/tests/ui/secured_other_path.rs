use oxbloom_cache::Cache;
use oxbloom_security::{AccessDenied, method_security};

mod caching {
    pub use oxbloom_cache::cacheable;
}

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[caching::cacheable(cache = self.users, key = id)]
    #[pre_authorize(role = "ADMIN")]
    async fn user(&self, id: u64) -> Result<u64, AccessDenied> {
        Ok(id)
    }
}

fn main() {}
