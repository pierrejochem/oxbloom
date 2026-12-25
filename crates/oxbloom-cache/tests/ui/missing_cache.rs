use oxbloom_cache::{Cache, cacheable};

struct Users {
    users: Cache,
}

impl Users {
    #[cacheable(key = id)]
    async fn user(&self, id: u64) -> Result<u64, String> {
        Ok(id)
    }
}

fn main() {}
