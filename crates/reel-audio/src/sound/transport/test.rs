use super::Transport;

#[test]
fn loop_wrapping() {
	let mut transport = Transport {
		position: 0,
		loop_region: Some((2, 5)),
		playing: true,
	};
	transport.position = 6;
	transport.increment_position(10);
	assert_eq!(transport.position, 4);
	transport.position = 1;
	transport.decrement_position();
	assert_eq!(transport.position, 3);
}

#[test]
fn seek_loop_wrapping() {
	let mut transport = Transport {
		position: 0,
		loop_region: Some((2, 5)),
		playing: true,
	};
	transport.seek_to(7, 10);
	assert_eq!(transport.position, 4);
	transport.seek_to(0, 10);
	assert_eq!(transport.position, 0);
	transport.seek_to(usize::MAX, 10);
	assert_eq!(transport.position, 2 + (usize::MAX - 2) % 3);
}

#[test]
fn seek_out_of_bounds() {
	let mut transport = Transport::new(5, None, false, 1, 10);
	transport.seek_to(100, 10);
	assert_eq!(transport.position, 10);
	assert!(!transport.playing);
	transport.seek_to(3, 10);
	assert_eq!(transport.position, 3);
	assert!(transport.playing);
}
