# Rusterm-Audio-VL
A Terminal User Interface (TUI) audio visualizer written in Rust.

by Gustavo Carrillo Castro

Rusterm-Audio-VL processes incoming audio streams—either from a local file or live microphone input—and extracts frequency and waveform data (bass, mids, highs, treble) to generate dynamic, real-time visualizations directly in your terminal.

cpal is used to connect to the default audio input device and create an input stream that runs on a dedicated background thred, this thread fills a lock 
free single producer single consumer ringbuf with f32 audio inforamation. The ringbufs consumer is given to a ratatui model/app struct which information is 
drawn from to create the visualizer using a barchart widget. Before this step the raw audio information is run through a FFT setup using the rust crate
fastfft to get decibel values for 1024 bins, where those bins are used to extract info from the 0-16khz audio range.
ELM architecture as described in the Ratatui documentation was the main inspiration for how the program was organized, following a model struct and message
enum to represent app state and app actions. With update and draw calls separated into different functions. 

### ***Features***

Classic Bar Chart: A standard frequency equalizer rendered in the terminal. Frequency data is divided into blocks, mapping amplitude to the height of the columns.

Audio Input Support
Live Microphone Input: Reacts dynamically to your environment or system audio.

### ***Tech Stack & Dependencies***

Ratatui / Crossterm: For handling terminal windowing, app state, and colored character drawing.

cpal: For audio file playback and cross-platform audio I/O.

fastfft: For Fast Fourier Transforms (FFT) to convert audio waveforms into usable frequency spectrum data.

ringbuf: Single producer single consumer lock free ring buffer, used to communicate between threads

anyhow: Simplified error handling

# Build and Running
The project should build normally on a rust stable release.

`cargo run` should take care of adding any dependencies and running the binary. 

The terminal being used should support colors, and the device should have an active mic input of some kind.

Comment: It builds fine on my windows laptop but I did not get a chance to test it on another os/device.
Please let me know if it doesn't build or work when you're testing. I believe linux requires ALSA development 
files: libasound2-dev on Debian and Ubuntu, alsa-lib-devel on Fedora which I did not account for.

# Testing
Testing was largely incremental at every feature step and manual, if you follow my commit history most of the commits involve gradually adding a feature 
and printing to terminal to see results. Once we had an input stream we printed sample snippets, once we had it normalized we added the gauge for raw
input level. Once we had a working FFT algorithm we could test ranges by setting up multiple gauges. Once we verified the bins were filled with data
as expected we could replace the placeholder outputs with the barchart. 

I think I strongly see where built in rust tests could fit in a little more than if I had stuck with the cell automation prompt for the project. In that sense
you can test if your rules approriately updates a cells coordinates, direction, speed, or any other traits every refresh. But for something like this entire
app I was far less comfortable with it. For something like mic input stream creation I can see how one might test it using built in rust tests, as there are
expected inputs/configurations and an expected output, likewise for something like updating the model state after a message. But for end 2 end testing when 
the application relies on mic input it is very out of my comfort levels.

# Example
This is a snippet of what it looks like running in windows terminal
![Visualizer Running in windows 11 terminal, cosmic girl by jamiroquai is the source of data](example_images/powershell_running.png)

This is a snippet of what it looks like running in vscodes terminal
![Visualizer Running in vscode terminal, me humming is the source of data](example_images/vscode_shell.png)

# Retrospective

### Worked
I think the project overall was very fun. It forced me to interact with parts of the language that I likely wouldn't have otherwise. Threads, shared 
memory, callback functions, and structs + enums to represent an app state and actions in something like ELM. Rather than just throwing everything into one
big coupled, multipurpose struct or code ball. Ratatui is very cool and the premade widgets are incredibly useful for getting something simple started, it
had fantastic readable documentation in my experience as well. I'm more confident in my ability to create a full application using rust, and rust as a
language for general purpose tasks, although the syntax/learning curve can be brutal. Cargo as usual is the most mature package/build manager I've used,
comparing it to makefiles, pythons virtual envs, vite for react, makes the previous look very unfinished. Cargo fmt, cargo check, cargo clippy, clean, 
it really makes you want to use nothing else.

### Failed
I did not use the module system to separate my code. The cpal mic input section of code should Likely have lived in an audio.rs file. And all of the ui
rendering code should have gone into a view.rs, with main.rs only keeping the main model and updates section of code.
I really did not give myself enough time for my original goals. A large portion of things relies on domain knowledge for usage of FFT and audio input
manipulation for the visualizer. There was a significant reliance on outside crates, sticking with the cell automata project likely would have let me
focus on applying rust, rather than gluing together all these separate rust crates, not that I didn't learn more about rust, but so much of my time
was spent trying to figure out these libraries and their common application patterns. Random cool features or optimizations had to be dropped for this mvp.
I used ai to create the rustdoc comments to replace of my hacky informal comments and they're obnoxiously long and verbose. In many ways they feel inferior
especially when the usage is a binary crate meant to be run, not really a library crate. A description of each functions goal feels sufficient in this case,
not the behemoth teardowns that take up more lines than the code itself it feels like. 
Choose a damn domain you're familiar with when the goal is to learn the language, not the domain. I knew nothing about audio data going in, go figure, this 
made an audio centric app quite damn difficult. All the intermittent steps sprinkled throughout the code to take raw data -> decibel bins where a surprise 
to me. The steps are simple bullet points when you google what do I need to do to get from point A to point B. But then you go and try to implement things
and it ends up being quite difficult.
I would have liked to use traits, and impls more. Seems like a missed opportunity.

### Lessons 
I need to scope down when it comes to planning a project. I always convince myself that since I feel somewhat comfortable with the building blocks of a 
language, or homworks that have you build tiny applications or complete existing code than surely I can make something interesting relatively easily. 
But reality hits hard, I need to seriously scope down and spend way more time building small one off experiment and test programs to learn the language,
tools, or a library/module one at a time. 
Time spent understanding docs is more valuable then blindly trying to hack together a solution. I spent an embarassing amount of time just setting up
the input stream portion of things, every example online approached it differently, considered different os's, or was tuned to their app. But so much of
it was decided by default values I hardly understand where my hours went to.

# How satisfied you are with the result and what you would like to improve in the future.
I'm a bit ticked off with my performance but I do find the result pretty fun. I find that my list of planned features only grew, often because I had to
drop features I originally planned on, or because in the midst of things you wish you did things differently. 
The bars right now are extremely jumpy, a good visualizer probably has some sort of decay, so bars don't go from peak, to nothing in an instant. Audio
playback as the source of input became unfeasible almost immediately. cpal made connecting to the mic simple, but is not a playback library. But then 
something like rodio which is for playback would have meant jumping through some complicated hoops to extract info from it. Everything listed in the stretch
goals below pretty much. Labels for the bins so each frequency is communicated. Raising and reducing gain. Ability to swap out visualizers. 

# contribution and acknowledgements of sources, tutorials, and AI assistance
Liberal usage of crate docs, crate repo example code, and community examples (I joined the rust audio discord) were entirely necessary for this to
get even close to started. As well as resources for understanding auio formats and steps needed to make it useful for visualizers. 

[Ratatui Elm Docs](https://ratatui.rs/concepts/application-patterns/the-elm-architecture/)

[Ratatui widgets docs](https://docs.rs/ratatui/latest/ratatui/widgets/index.html)

[Cpal repo](https://github.com/RustAudio/cpal/tree/master/examples)

[Visualise the frequencies of a signal in real time](https://juce.com/tutorials/tutorial_spectrum_analyser/)

[Ringbuff docs](https://docs.rs/ringbuf/latest/ringbuf/)

[Rustfft docs](https://docs.rs/rustfft/latest/rustfft/)

[Audio in time domain to frequency domain](https://muneebsa.medium.com/deep-learning-101-lesson-23-the-basics-of-audio-signal-processing-with-fft-ffef65689c1d)

AI Acknowledgement

AI google search as usual is incredibly handy in quick answers to syntax related questions. Web chat ai was continuously used to suggest improvements, elaborate on my understanding of the application, design patterns, and data transformations, rust doc creation, and tons of help with iterators, maps,
folds and the like (I see why they're so instrumental now, the amount of loops you save yourself from writing by using a map and iter are insane). 
Learning how different crates work, how code should be organized, and debugging.


# Roadmap & Stretch Goals
While the core focus is on the visualizer, the eventual goal is to expand the project into a fully-featured terminal audio player with dedicated TUI windows.

[ ] Key actions such as gain+-, pause, resume, next track, change colorscheme

[ ] Non-mic input/playback of audio files

[ ] Alternate visualizer modes, rainfall/tetris style 

[ ] Playback Controls: Runtime keybindings for Play, Pause, and Stop.

[ ] Scrubbing: Fast forward and reverse track seeking (5-second increments).

[ ] Track Timeline: A visual progress bar tied to the track's percentage of completion.

[ ] TUI File Browser: A dedicated window to navigate directories, view audio files, and select tracks at runtime.

[ ] Metadata Extraction: Read and display ID3 tags/metadata (Artist, Title, Album) instead of raw filenames.

[ ] Terminal Album Art: Extract and render music/album covers directly in the terminal using block characters or sixel graphics.

About
Author: Gustavo Carrillo Castro (gustav5@pdx.edu)

Course: CS523: Programming Rust

This project is built as a course project exploring Rust's concurrency, app state management, and real-time data processing.


## License

Copyright [2026] [Gustavo Carrillo Castro]

Licensed under the Apache License, Version 2.0 (the "License"); you may not use this file except in compliance with the License. You may obtain a copy of the License at

http://www.apache.org/licenses/LICENSE-2.0

*(For the complete terms and conditions of the license, please refer to the referenced web documents.)*
