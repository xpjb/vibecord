use std::collections::HashSet;

#[derive(Clone, Copy, Debug)]
pub struct StandardEmoji {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub glyph: &'static str,
    pub category: &'static str,
}

pub const STANDARD_EMOJIS: &[StandardEmoji] = &[
    // Faces
    StandardEmoji { name: "grinning", aliases: &["grinning_face"], glyph: "😀", category: "Faces" },
    StandardEmoji { name: "smiley", aliases: &[], glyph: "😃", category: "Faces" },
    StandardEmoji { name: "smile", aliases: &["happy"], glyph: "😄", category: "Faces" },
    StandardEmoji { name: "grin", aliases: &[], glyph: "😁", category: "Faces" },
    StandardEmoji { name: "laughing", aliases: &["satisfied", "xd"], glyph: "😆", category: "Faces" },
    StandardEmoji { name: "sweat_smile", aliases: &[], glyph: "😅", category: "Faces" },
    StandardEmoji { name: "rofl", aliases: &["rolling_on_the_floor_laughing"], glyph: "🤣", category: "Faces" },
    StandardEmoji { name: "joy", aliases: &["lol", "lmao"], glyph: "😂", category: "Faces" },
    StandardEmoji { name: "slight_smile", aliases: &["slightly_smiling_face"], glyph: "🙂", category: "Faces" },
    StandardEmoji { name: "upside_down", aliases: &["upside_down_face"], glyph: "🙃", category: "Faces" },
    StandardEmoji { name: "wink", aliases: &[], glyph: "😉", category: "Faces" },
    StandardEmoji { name: "blush", aliases: &[], glyph: "😊", category: "Faces" },
    StandardEmoji { name: "innocent", aliases: &["angel"], glyph: "😇", category: "Faces" },
    StandardEmoji { name: "smiling_face_with_3_hearts", aliases: &["in_love"], glyph: "🥰", category: "Faces" },
    StandardEmoji { name: "heart_eyes", aliases: &[], glyph: "😍", category: "Faces" },
    StandardEmoji { name: "star_struck", aliases: &[], glyph: "🤩", category: "Faces" },
    StandardEmoji { name: "kissing_heart", aliases: &["kiss"], glyph: "😘", category: "Faces" },
    StandardEmoji { name: "yum", aliases: &[], glyph: "😋", category: "Faces" },
    StandardEmoji { name: "stuck_out_tongue", aliases: &["tongue"], glyph: "😛", category: "Faces" },
    StandardEmoji { name: "stuck_out_tongue_winking_eye", aliases: &["wink_tongue"], glyph: "😜", category: "Faces" },
    StandardEmoji { name: "zany_face", aliases: &["crazy"], glyph: "🤪", category: "Faces" },
    StandardEmoji { name: "money_mouth", aliases: &["money_mouth_face"], glyph: "🤑", category: "Faces" },
    StandardEmoji { name: "hugging", aliases: &["hug"], glyph: "🤗", category: "Faces" },
    StandardEmoji { name: "shushing_face", aliases: &["shh", "quiet"], glyph: "🤫", category: "Faces" },
    StandardEmoji { name: "thinking", aliases: &["hmm", "think"], glyph: "🤔", category: "Faces" },
    StandardEmoji { name: "zipper_mouth", aliases: &["zipper_mouth_face"], glyph: "🤐", category: "Faces" },
    StandardEmoji { name: "raised_eyebrow", aliases: &["sus"], glyph: "🤨", category: "Faces" },
    StandardEmoji { name: "neutral_face", aliases: &["meh"], glyph: "😐", category: "Faces" },
    StandardEmoji { name: "expressionless", aliases: &[], glyph: "😑", category: "Faces" },
    StandardEmoji { name: "no_mouth", aliases: &[], glyph: "😶", category: "Faces" },
    StandardEmoji { name: "smirk", aliases: &[], glyph: "😏", category: "Faces" },
    StandardEmoji { name: "unamused", aliases: &[], glyph: "😒", category: "Faces" },
    StandardEmoji { name: "rolling_eyes", aliases: &["roll_eyes"], glyph: "🙄", category: "Faces" },
    StandardEmoji { name: "grimacing", aliases: &["awkward", "yikes"], glyph: "😬", category: "Faces" },
    StandardEmoji { name: "relieved", aliases: &[], glyph: "😌", category: "Faces" },
    StandardEmoji { name: "pensive", aliases: &[], glyph: "😔", category: "Faces" },
    StandardEmoji { name: "sleepy", aliases: &[], glyph: "😪", category: "Faces" },
    StandardEmoji { name: "sleeping", aliases: &["sleep"], glyph: "😴", category: "Faces" },
    StandardEmoji { name: "mask", aliases: &[], glyph: "😷", category: "Faces" },
    StandardEmoji { name: "nauseated_face", aliases: &["sick"], glyph: "🤢", category: "Faces" },
    StandardEmoji { name: "face_vomiting", aliases: &["vomit", "puke"], glyph: "🤮", category: "Faces" },
    StandardEmoji { name: "hot_face", aliases: &["hot"], glyph: "🥵", category: "Faces" },
    StandardEmoji { name: "cold_face", aliases: &["cold", "freezing"], glyph: "🥶", category: "Faces" },
    StandardEmoji { name: "woozy_face", aliases: &["woozy", "drunk"], glyph: "🥴", category: "Faces" },
    StandardEmoji { name: "dizzy_face", aliases: &[], glyph: "😵", category: "Faces" },
    StandardEmoji { name: "exploding_head", aliases: &["mind_blown"], glyph: "🤯", category: "Faces" },
    StandardEmoji { name: "cowboy", aliases: &["yeehaw"], glyph: "🤠", category: "Faces" },
    StandardEmoji { name: "partying_face", aliases: &["party_face"], glyph: "🥳", category: "Faces" },
    StandardEmoji { name: "sunglasses", aliases: &["cool"], glyph: "😎", category: "Faces" },
    StandardEmoji { name: "nerd", aliases: &["nerd_face"], glyph: "🤓", category: "Faces" },
    StandardEmoji { name: "monocle_face", aliases: &["monocle"], glyph: "🧐", category: "Faces" },
    StandardEmoji { name: "confused", aliases: &[], glyph: "😕", category: "Faces" },
    StandardEmoji { name: "worried", aliases: &[], glyph: "😟", category: "Faces" },
    StandardEmoji { name: "slight_frown", aliases: &["slightly_frowning_face"], glyph: "🙁", category: "Faces" },
    StandardEmoji { name: "open_mouth", aliases: &["gasp"], glyph: "😮", category: "Faces" },
    StandardEmoji { name: "hushed", aliases: &[], glyph: "😯", category: "Faces" },
    StandardEmoji { name: "astonished", aliases: &["shocked"], glyph: "😲", category: "Faces" },
    StandardEmoji { name: "flushed", aliases: &["blushed"], glyph: "😳", category: "Faces" },
    StandardEmoji { name: "pleading_face", aliases: &["pleading", "uwu"], glyph: "🥺", category: "Faces" },
    StandardEmoji { name: "frowning", aliases: &[], glyph: "😦", category: "Faces" },
    StandardEmoji { name: "fearful", aliases: &[], glyph: "😨", category: "Faces" },
    StandardEmoji { name: "cold_sweat", aliases: &[], glyph: "😰", category: "Faces" },
    StandardEmoji { name: "cry", aliases: &["sad"], glyph: "😢", category: "Faces" },
    StandardEmoji { name: "sob", aliases: &["crying"], glyph: "😭", category: "Faces" },
    StandardEmoji { name: "scream", aliases: &[], glyph: "😱", category: "Faces" },
    StandardEmoji { name: "confounded", aliases: &[], glyph: "😖", category: "Faces" },
    StandardEmoji { name: "persevere", aliases: &[], glyph: "😣", category: "Faces" },
    StandardEmoji { name: "disappointed", aliases: &[], glyph: "😞", category: "Faces" },
    StandardEmoji { name: "sweat", aliases: &[], glyph: "😓", category: "Faces" },
    StandardEmoji { name: "weary", aliases: &[], glyph: "😩", category: "Faces" },
    StandardEmoji { name: "tired_face", aliases: &["tired"], glyph: "😫", category: "Faces" },
    StandardEmoji { name: "yawning_face", aliases: &["yawn"], glyph: "🥱", category: "Faces" },
    StandardEmoji { name: "triumph", aliases: &[], glyph: "😤", category: "Faces" },
    StandardEmoji { name: "rage", aliases: &["pout", "mad"], glyph: "😡", category: "Faces" },
    StandardEmoji { name: "angry", aliases: &[], glyph: "😠", category: "Faces" },
    StandardEmoji { name: "cursing_face", aliases: &["swearing", "symbols_over_mouth"], glyph: "🤬", category: "Faces" },
    StandardEmoji { name: "smiling_imp", aliases: &["devil"], glyph: "😈", category: "Faces" },
    StandardEmoji { name: "skull", aliases: &["dead", "ded"], glyph: "💀", category: "Faces" },
    StandardEmoji { name: "poop", aliases: &["hankey", "shit"], glyph: "💩", category: "Faces" },
    StandardEmoji { name: "clown", aliases: &["clown_face"], glyph: "🤡", category: "Faces" },
    StandardEmoji { name: "ghost", aliases: &[], glyph: "👻", category: "Faces" },
    StandardEmoji { name: "alien", aliases: &[], glyph: "👽", category: "Faces" },
    StandardEmoji { name: "robot", aliases: &["bot"], glyph: "🤖", category: "Faces" },
    StandardEmoji { name: "moyai", aliases: &["moai"], glyph: "🗿", category: "Faces" },

    // Gestures & People
    StandardEmoji { name: "thumbsup", aliases: &["+1", "thumbup", "yes"], glyph: "👍", category: "Gestures" },
    StandardEmoji { name: "thumbsdown", aliases: &["-1", "thumbdown", "no"], glyph: "👎", category: "Gestures" },
    StandardEmoji { name: "ok_hand", aliases: &["ok"], glyph: "👌", category: "Gestures" },
    StandardEmoji { name: "v", aliases: &["peace"], glyph: "✌️", category: "Gestures" },
    StandardEmoji { name: "crossed_fingers", aliases: &["fingers_crossed", "luck"], glyph: "🤞", category: "Gestures" },
    StandardEmoji { name: "metal", aliases: &["rock"], glyph: "🤘", category: "Gestures" },
    StandardEmoji { name: "call_me", aliases: &["shaka"], glyph: "🤙", category: "Gestures" },
    StandardEmoji { name: "point_left", aliases: &[], glyph: "👈", category: "Gestures" },
    StandardEmoji { name: "point_right", aliases: &[], glyph: "👉", category: "Gestures" },
    StandardEmoji { name: "point_up_2", aliases: &["point_up"], glyph: "👆", category: "Gestures" },
    StandardEmoji { name: "point_down", aliases: &[], glyph: "👇", category: "Gestures" },
    StandardEmoji { name: "wave", aliases: &["hi", "hello", "bye"], glyph: "👋", category: "Gestures" },
    StandardEmoji { name: "raised_hand", aliases: &["hand", "stop"], glyph: "✋", category: "Gestures" },
    StandardEmoji { name: "vulcan", aliases: &["spock"], glyph: "🖖", category: "Gestures" },
    StandardEmoji { name: "clap", aliases: &["applause"], glyph: "👏", category: "Gestures" },
    StandardEmoji { name: "raised_hands", aliases: &["hooray"], glyph: "🙌", category: "Gestures" },
    StandardEmoji { name: "pray", aliases: &["please", "thanks", "dorime"], glyph: "🙏", category: "Gestures" },
    StandardEmoji { name: "handshake", aliases: &["deal"], glyph: "🤝", category: "Gestures" },
    StandardEmoji { name: "muscle", aliases: &["flex", "strong"], glyph: "💪", category: "Gestures" },
    StandardEmoji { name: "eyes", aliases: &["look", "looking"], glyph: "👀", category: "Gestures" },
    StandardEmoji { name: "brain", aliases: &["smart"], glyph: "🧠", category: "Gestures" },
    StandardEmoji { name: "shrug", aliases: &[], glyph: "🤷", category: "Gestures" },
    StandardEmoji { name: "facepalm", aliases: &[], glyph: "🤦", category: "Gestures" },

    // Hearts & Symbols
    StandardEmoji { name: "heart", aliases: &["love", "red_heart"], glyph: "❤️", category: "Symbols" },
    StandardEmoji { name: "orange_heart", aliases: &[], glyph: "🧡", category: "Symbols" },
    StandardEmoji { name: "yellow_heart", aliases: &[], glyph: "💛", category: "Symbols" },
    StandardEmoji { name: "green_heart", aliases: &[], glyph: "💚", category: "Symbols" },
    StandardEmoji { name: "blue_heart", aliases: &[], glyph: "💙", category: "Symbols" },
    StandardEmoji { name: "purple_heart", aliases: &[], glyph: "💜", category: "Symbols" },
    StandardEmoji { name: "black_heart", aliases: &[], glyph: "🖤", category: "Symbols" },
    StandardEmoji { name: "white_heart", aliases: &[], glyph: "🤍", category: "Symbols" },
    StandardEmoji { name: "broken_heart", aliases: &[], glyph: "💔", category: "Symbols" },
    StandardEmoji { name: "sparkling_heart", aliases: &[], glyph: "💖", category: "Symbols" },
    StandardEmoji { name: "fire", aliases: &["lit", "flame"], glyph: "🔥", category: "Symbols" },
    StandardEmoji { name: "100", aliases: &["hundred"], glyph: "💯", category: "Symbols" },
    StandardEmoji { name: "sparkles", aliases: &["shiny"], glyph: "✨", category: "Symbols" },
    StandardEmoji { name: "star", aliases: &[], glyph: "⭐", category: "Symbols" },
    StandardEmoji { name: "star2", aliases: &["glowing_star"], glyph: "🌟", category: "Symbols" },
    StandardEmoji { name: "zap", aliases: &["lightning", "bolt"], glyph: "⚡", category: "Symbols" },
    StandardEmoji { name: "boom", aliases: &["collision", "explosion"], glyph: "💥", category: "Symbols" },
    StandardEmoji { name: "sweat_drops", aliases: &[], glyph: "💦", category: "Symbols" },
    StandardEmoji { name: "dash", aliases: &["fast"], glyph: "💨", category: "Symbols" },
    StandardEmoji { name: "zzz", aliases: &[], glyph: "💤", category: "Symbols" },
    StandardEmoji { name: "speech_balloon", aliases: &["chat"], glyph: "💬", category: "Symbols" },
    StandardEmoji { name: "thought_balloon", aliases: &[], glyph: "💭", category: "Symbols" },
    StandardEmoji { name: "white_check_mark", aliases: &["check", "done"], glyph: "✅", category: "Symbols" },
    StandardEmoji { name: "x", aliases: &["cross", "wrong"], glyph: "❌", category: "Symbols" },
    StandardEmoji { name: "warning", aliases: &["warn", "alert"], glyph: "⚠️", category: "Symbols" },
    StandardEmoji { name: "no_entry", aliases: &[], glyph: "⛔", category: "Symbols" },
    StandardEmoji { name: "question", aliases: &[], glyph: "❓", category: "Symbols" },
    StandardEmoji { name: "exclamation", aliases: &[], glyph: "❗", category: "Symbols" },
    StandardEmoji { name: "bangbang", aliases: &[], glyph: "‼️", category: "Symbols" },
    StandardEmoji { name: "rotating_light", aliases: &["siren", "police"], glyph: "🚨", category: "Symbols" },
    StandardEmoji { name: "cyclone", aliases: &["spiral"], glyph: "🌀", category: "Symbols" },
    StandardEmoji { name: "rainbow", aliases: &[], glyph: "🌈", category: "Symbols" },
    StandardEmoji { name: "sunny", aliases: &["sun"], glyph: "☀️", category: "Symbols" },
    StandardEmoji { name: "cloud", aliases: &[], glyph: "☁️", category: "Symbols" },
    StandardEmoji { name: "snowflake", aliases: &["snow"], glyph: "❄️", category: "Symbols" },
    StandardEmoji { name: "crescent_moon", aliases: &["moon"], glyph: "🌙", category: "Symbols" },

    // Objects, Food & Animals
    StandardEmoji { name: "tada", aliases: &["party", "congrats"], glyph: "🎉", category: "Objects" },
    StandardEmoji { name: "confetti_ball", aliases: &[], glyph: "🎊", category: "Objects" },
    StandardEmoji { name: "balloon", aliases: &[], glyph: "🎈", category: "Objects" },
    StandardEmoji { name: "gift", aliases: &["present"], glyph: "🎁", category: "Objects" },
    StandardEmoji { name: "trophy", aliases: &["win", "winner"], glyph: "🏆", category: "Objects" },
    StandardEmoji { name: "medal", aliases: &["first_place"], glyph: "🥇", category: "Objects" },
    StandardEmoji { name: "crown", aliases: &["king", "queen"], glyph: "👑", category: "Objects" },
    StandardEmoji { name: "gem", aliases: &["diamond"], glyph: "💎", category: "Objects" },
    StandardEmoji { name: "rocket", aliases: &["ship", "launch"], glyph: "🚀", category: "Objects" },
    StandardEmoji { name: "airplane", aliases: &["plane"], glyph: "✈️", category: "Objects" },
    StandardEmoji { name: "car", aliases: &["red_car"], glyph: "🚗", category: "Objects" },
    StandardEmoji { name: "alarm_clock", aliases: &["clock"], glyph: "⏰", category: "Objects" },
    StandardEmoji { name: "hourglass", aliases: &[], glyph: "⏳", category: "Objects" },
    StandardEmoji { name: "bell", aliases: &["ping"], glyph: "🔔", category: "Objects" },
    StandardEmoji { name: "loudspeaker", aliases: &["announce"], glyph: "📢", category: "Objects" },
    StandardEmoji { name: "bulb", aliases: &["idea"], glyph: "💡", category: "Objects" },
    StandardEmoji { name: "wrench", aliases: &["fix"], glyph: "🔧", category: "Objects" },
    StandardEmoji { name: "hammer", aliases: &["build"], glyph: "🔨", category: "Objects" },
    StandardEmoji { name: "gear", aliases: &["settings"], glyph: "⚙️", category: "Objects" },
    StandardEmoji { name: "lock", aliases: &[], glyph: "🔒", category: "Objects" },
    StandardEmoji { name: "key", aliases: &[], glyph: "🔑", category: "Objects" },
    StandardEmoji { name: "mag", aliases: &["search"], glyph: "🔍", category: "Objects" },
    StandardEmoji { name: "camera", aliases: &["photo"], glyph: "📷", category: "Objects" },
    StandardEmoji { name: "computer", aliases: &["laptop"], glyph: "💻", category: "Objects" },
    StandardEmoji { name: "headphones", aliases: &["music"], glyph: "🎧", category: "Objects" },
    StandardEmoji { name: "microphone", aliases: &["mic"], glyph: "🎤", category: "Objects" },
    StandardEmoji { name: "notes", aliases: &["musical_notes"], glyph: "🎶", category: "Objects" },
    StandardEmoji { name: "video_game", aliases: &["game", "gaming"], glyph: "🎮", category: "Objects" },
    StandardEmoji { name: "game_die", aliases: &["dice"], glyph: "🎲", category: "Objects" },
    StandardEmoji { name: "dart", aliases: &["bullseye"], glyph: "🎯", category: "Objects" },
    StandardEmoji { name: "coffee", aliases: &[], glyph: "☕", category: "Food" },
    StandardEmoji { name: "beer", aliases: &["cheers"], glyph: "🍺", category: "Food" },
    StandardEmoji { name: "beers", aliases: &[], glyph: "🍻", category: "Food" },
    StandardEmoji { name: "pizza", aliases: &[], glyph: "🍕", category: "Food" },
    StandardEmoji { name: "hamburger", aliases: &["burger"], glyph: "🍔", category: "Food" },
    StandardEmoji { name: "fries", aliases: &[], glyph: "🍟", category: "Food" },
    StandardEmoji { name: "taco", aliases: &[], glyph: "🌮", category: "Food" },
    StandardEmoji { name: "sandwich", aliases: &[], glyph: "🥪", category: "Food" },
    StandardEmoji { name: "cucumber", aliases: &["pickle"], glyph: "🥒", category: "Food" },
    StandardEmoji { name: "cake", aliases: &["birthday"], glyph: "🎂", category: "Food" },
    StandardEmoji { name: "cookie", aliases: &[], glyph: "🍪", category: "Food" },
    StandardEmoji { name: "apple", aliases: &[], glyph: "🍎", category: "Food" },
    StandardEmoji { name: "banana", aliases: &[], glyph: "🍌", category: "Food" },
    StandardEmoji { name: "peach", aliases: &[], glyph: "🍑", category: "Food" },
    StandardEmoji { name: "eggplant", aliases: &[], glyph: "🍆", category: "Food" },
    StandardEmoji { name: "hot_pepper", aliases: &["chili", "spicy"], glyph: "🌶️", category: "Food" },
    StandardEmoji { name: "dog", aliases: &["puppy"], glyph: "🐶", category: "Animals" },
    StandardEmoji { name: "cat", aliases: &["kitty"], glyph: "🐱", category: "Animals" },
    StandardEmoji { name: "fox", aliases: &["fox_face"], glyph: "🦊", category: "Animals" },
    StandardEmoji { name: "bear", aliases: &[], glyph: "🐻", category: "Animals" },
    StandardEmoji { name: "panda_face", aliases: &["panda"], glyph: "🐼", category: "Animals" },
    StandardEmoji { name: "frog", aliases: &["pepe"], glyph: "🐸", category: "Animals" },
    StandardEmoji { name: "monkey_face", aliases: &["monkey"], glyph: "🐵", category: "Animals" },
    StandardEmoji { name: "chicken", aliases: &[], glyph: "🐔", category: "Animals" },
    StandardEmoji { name: "penguin", aliases: &[], glyph: "🐧", category: "Animals" },
    StandardEmoji { name: "eagle", aliases: &[], glyph: "🦅", category: "Animals" },
    StandardEmoji { name: "duck", aliases: &[], glyph: "🦆", category: "Animals" },
    StandardEmoji { name: "owl", aliases: &[], glyph: "🦉", category: "Animals" },
    StandardEmoji { name: "wolf", aliases: &[], glyph: "🐺", category: "Animals" },
    StandardEmoji { name: "unicorn", aliases: &[], glyph: "🦄", category: "Animals" },
    StandardEmoji { name: "bee", aliases: &[], glyph: "🐝", category: "Animals" },
    StandardEmoji { name: "bug", aliases: &[], glyph: "🐛", category: "Animals" },
    StandardEmoji { name: "crab", aliases: &["rust"], glyph: "🦀", category: "Animals" },
    StandardEmoji { name: "octopus", aliases: &[], glyph: "🐙", category: "Animals" },
    StandardEmoji { name: "whale", aliases: &[], glyph: "🐳", category: "Animals" },
    StandardEmoji { name: "shark", aliases: &[], glyph: "🦈", category: "Animals" },
    StandardEmoji { name: "turtle", aliases: &[], glyph: "🐢", category: "Animals" },
    StandardEmoji { name: "snake", aliases: &[], glyph: "🐍", category: "Animals" },
    StandardEmoji { name: "dragon", aliases: &[], glyph: "🐉", category: "Animals" },
    StandardEmoji { name: "t_rex", aliases: &["dino"], glyph: "🦖", category: "Animals" },
    StandardEmoji { name: "rose", aliases: &[], glyph: "🌹", category: "Animals" },
    StandardEmoji { name: "four_leaf_clover", aliases: &["clover"], glyph: "🍀", category: "Animals" },
    StandardEmoji { name: "mushroom", aliases: &["shroom"], glyph: "🍄", category: "Animals" },
];

pub fn lookup_standard_emoji(name: &str) -> Option<&'static str> {
    let q = name.trim();
    if q.is_empty() {
        return None;
    }
    STANDARD_EMOJIS.iter().find_map(|e| {
        if e.name.eq_ignore_ascii_case(q) || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(q)) {
            Some(e.glyph)
        } else {
            None
        }
    })
}

pub fn search_standard_emojis(query: &str, limit: usize) -> Vec<&'static StandardEmoji> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return STANDARD_EMOJIS.iter().take(limit).collect();
    }
    let mut exact = Vec::new();
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for e in STANDARD_EMOJIS {
        if e.name == q || e.aliases.iter().any(|a| *a == q) {
            exact.push(e);
        } else if e.name.starts_with(&q) || e.aliases.iter().any(|a| a.starts_with(&q)) {
            prefix.push(e);
        } else if e.name.contains(&q) || e.aliases.iter().any(|a| a.contains(&q)) {
            contains.push(e);
        }
    }
    exact
        .into_iter()
        .chain(prefix)
        .chain(contains)
        .take(limit)
        .collect()
}

/// Replace standard `:shortcode:` tokens outside code blocks, inline code, and URLs
/// with their Unicode emoji glyphs, preserving any shortcode shadowed by a server custom emoji.
pub fn expand_standard_shortcodes(body: &str, custom_names_lower: &HashSet<String>) -> String {
    if !body.contains(':') {
        return body.to_owned();
    }
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0usize;
    let mut in_fence = false;
    let mut in_inline_code = false;
    while i < bytes.len() {
        if !in_inline_code && bytes[i..].starts_with(b"```") {
            in_fence = !in_fence;
            out.push_str("```");
            i += 3;
            continue;
        }
        if !in_fence && bytes[i] == b'`' {
            in_inline_code = !in_inline_code;
            out.push('`');
            i += 1;
            continue;
        }
        if !in_fence
            && !in_inline_code
            && (bytes[i..].starts_with(b"https://") || bytes[i..].starts_with(b"http://"))
        {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push_str(&body[start..i]);
            continue;
        }
        if !in_fence && !in_inline_code && bytes[i] == b'<' {
            if let Some(rel_end) = body[i..].find('>') {
                let tok = &body[i..=i + rel_end];
                if vibecord_proto::parse_custom_emoji_token(tok).is_some() {
                    out.push_str(tok);
                    i += rel_end + 1;
                    continue;
                }
            }
        }
        if !in_fence && !in_inline_code && bytes[i] == b':' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && end - start < 32
                && (bytes[end].is_ascii_alphanumeric()
                    || bytes[end] == b'_'
                    || bytes[end] == b'-'
                    || bytes[end] == b'+')
            {
                end += 1;
            }
            if end - start >= 1 && end < bytes.len() && bytes[end] == b':' {
                let lower = body[start..end].to_ascii_lowercase();
                if !custom_names_lower.contains(&lower)
                    && let Some(glyph) = lookup_standard_emoji(&lower)
                {
                    out.push_str(glyph);
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcodes_lookup_and_expand_respecting_code_and_custom() {
        assert_eq!(lookup_standard_emoji("fire"), Some("🔥"));
        assert_eq!(lookup_standard_emoji("+1"), Some("👍"));
        assert_eq!(lookup_standard_emoji("unknown_nope"), None);

        let mut custom = HashSet::new();
        custom.insert("skull".into());
        assert_eq!(
            expand_standard_shortcodes(":fire: `:fire:` :skull: https://x.co/:fire:", &custom),
            "🔥 `:fire:` :skull: https://x.co/:fire:"
        );
    }
}
