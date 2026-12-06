use cluster_core::visualization::draw_cluster_frame;
use simulator::create_128x128_simulator;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut sim = create_128x128_simulator()?;

    // Create the cluster layout
    let layout = cluster_core::sample::sample_layout()?;

    // Use your existing draw_cluster_frame function
    sim.run_with_callback(|display, frame| draw_cluster_frame(display, &layout, frame))
}
