use reel_core::budget::{BudgetPool, Domain, OwnedBytes};
use std::sync::Arc;

#[test]
fn immutable_views_preserve_allocation_and_transfer_its_complete_capacity() {
    let input = BudgetPool::new(128);
    let output = BudgetPool::new(1024);
    let data: Vec<u8> = (0..128).collect();
    let address = data.as_ptr();
    let capacity = data.capacity();
    let mut bytes = OwnedBytes::new(data, &input, Domain::Archive)
        .unwrap()
        .into_slice(40..120)
        .unwrap()
        .into_slice(20..50)
        .unwrap();
    assert_eq!(bytes.as_slice(), (60..90).collect::<Vec<_>>());
    assert_eq!(bytes.as_slice().as_ptr(), address.wrapping_add(60));
    assert_eq!(bytes.capacity(), capacity);
    assert!(
        bytes
            .transfer_to(&BudgetPool::new(30), Domain::Image)
            .is_err()
    );
    assert_eq!(input.usage().bytes, capacity as u64);
    bytes.transfer_to(&input, Domain::Decode).unwrap();
    assert_eq!(input.used(Domain::Archive), 0);
    assert_eq!(input.usage().peak_bytes, capacity as u64);
    bytes.transfer_to(&output, Domain::Image).unwrap();
    assert_eq!(input.usage().bytes, 0);
    let bytes = Arc::new(bytes);
    let other = bytes.clone();
    drop(bytes);
    assert_eq!(output.usage().bytes, capacity as u64);
    let bytes = Arc::try_unwrap(other).unwrap();
    let invalid = bytes.into_slice(0..31).unwrap_err().request;
    invalid.handoff(|data| {
        assert_eq!(output.usage().bytes, capacity as u64);
        assert_eq!(data.as_ptr(), address);
        assert_eq!(data, (60..90).collect::<Vec<_>>());
        assert_eq!(data.capacity(), capacity);
    });
    assert_eq!(output.usage().bytes, 0);
}
