fn main() {
    // The migrations are built in, and a new file alone doesn't build it again.
    println!("cargo:rerun-if-changed=migrations");
}
