# Types and Compile-Time Computation

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/boostrap.md)

Start from the [Type System Overview](index.md) for the complete reading map. Type values, identity, parameterization, refinement, user-defined data declarations, rows, and runtime environments are each specified in their dedicated chapters.

For compile-time stage rules, see the [Comptime Overview](../comptime/index.md); for operation checking across stages, see [Normalization and Instantiation](../comptime/normalization-and-instantiation.md); for type factories and normal-form heads, see [Purity and Normal Form](../comptime/purity-and-normal-form.md).

An uninstantiated type does not mean an absence of usable facts: active contracts can justify operations immediately, while computations that require concrete inputs preserve their dependencies until instantiation.
