// Each owning crate loads this macro in its own scope. It uses no crate items.
// The method signature is supplied by the caller to preserve its API.
macro_rules! enum_labels {
    (
        $(#[$enum_attr:meta])*
        $enum_vis:vis enum $name:ident {
            $($(#[$variant_attr:meta])* $variant:ident => $label:literal),+ $(,)?
        }
        $(#[$method_attr:meta])*
        $method_vis:vis $keyword:ident $($signature:tt)+
    ) => {
        $(#[$enum_attr])*
        $enum_vis enum $name {
            $($(#[$variant_attr])* $variant,)+
        }

        impl $name {
            $(#[$method_attr])*
            $method_vis $keyword $($signature)+ {
                match enum_labels!(@receiver $keyword $($signature)+) {
                    $(Self::$variant => $label,)+
                }
            }
        }
    };

    (@receiver const $($signature:tt)+) => { enum_labels!(@receiver $($signature)+) };
    (@receiver fn as_str(&$receiver:ident) -> $result:ty) => { $receiver };
    (@receiver fn as_str($receiver:ident) -> $result:ty) => { $receiver };
}
