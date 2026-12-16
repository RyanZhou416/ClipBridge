#![allow(clippy::disallowed_methods, reason = "G4 UUID 唯一来源")]

pub fn new_uuid_v7() -> String {
	uuid::Uuid::now_v7().to_string()
}

pub fn new_profile_id() -> String {
	new_uuid_v7()
}
