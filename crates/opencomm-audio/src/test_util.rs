//! Helpers for the unit tests.

use opencomm_core::model::ChannelIndex;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    f64::consts::TAU,
};

pub fn channel(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).unwrap()
}

pub fn sine(rate: u32, hz: f64, amplitude: f64, seconds: f64) -> Vec<f32> {
    let rate = f64::from(rate);
    (0..(rate * seconds) as usize)
        .map(|n| (amplitude * (TAU * hz * n as f64 / rate).sin()) as f32)
        .collect()
}

pub fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

thread_local!(static COUNT: Cell<Option<u64>> = const { Cell::new(None) });

struct Counting;

fn hit() {
    let _ = COUNT.try_with(|count| count.set(count.get().map(|n| n + 1)));
}

// SAFETY: forwards everything to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        hit();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        hit();
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        hit();
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Uses of the heap by this thread while `f` runs, freeing included.
pub fn count_allocations(f: impl FnOnce()) -> u64 {
    COUNT.with(|count| count.set(Some(0)));
    f();
    COUNT.with(|count| count.take()).unwrap_or_default()
}
