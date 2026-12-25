use oxbloom_cache::{Cache, cacheable};
use oxbloom_security::{AccessDenied, Authentication, method_security};

fn keep(_: Option<&Authentication>, _: &Vec<u64>) -> bool {
    true
}

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[pre_authorize(authenticated)]
    #[post_authorize(custom = keep(returned))]
    #[cacheable(cache = self.users, key = ids)]
    async fn some(&self, ids: Vec<u64>) -> Result<Vec<u64>, AccessDenied> {
        Ok(ids)
    }
}

fn main() {}
