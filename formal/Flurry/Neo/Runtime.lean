import Flurry.Neo.Runtime.Direct
import Flurry.Neo.Runtime.Atomic
import Flurry.Neo.Runtime.Drain
import Flurry.Neo.Runtime.Bridge
import Flurry.Neo.Runtime.Bounds
import Flurry.Neo.Runtime.Switch

/-!
Native runtime boundary. request_preservation is in the Runtime
namespace. Its hypotheses concern effective operation keys, binding order
and register conventions. The actual handler bodies are open parameters.
Lifecycle models continuation primitives of the native driver. Async states
the v0.1 scheduler obligations separately. No primitive is linked to the
compiled bytes of its implementation by the imports in this module.
-/
