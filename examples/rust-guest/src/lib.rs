#![no_std]
use core::panic::PanicInfo;
#[panic_handler]
fn panic(_info: &PanicInfo) -> ! { loop {} }
#[link(wasm_import_module = "host")]
extern "C" {
    fn log(v: i32);
    fn kv_put(k: i32, v: i32);
    fn kv_get(k: i32) -> i32;
}
#[no_mangle]
pub extern "C" fn run() -> i32 {
    unsafe {
        log(42);
        kv_put(3, 99);
        kv_get(3)
    }
}
