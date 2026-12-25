use oxbloom_cache::{Cache, cacheable};

struct Users {
    users: Cache,
}

impl Users {
    #[cacheable(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<impl Copy, String> {
        Ok(id)
    }
}

fn main() {}
