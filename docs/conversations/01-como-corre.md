# Capítulo 1 · Cómo corre Livewalk

**Gustavo:** Cuando corro `lcw explain "Engine::analyze"`, ¿qué pasa de punta a
punta?

**Claude:** Son cuatro pasos, y cada uno vive en un crate distinto.

```
lcw explain …                      bins/lcw-cli
   │
   ▼
lcw_agent::load                    ¿hay un graph.sqlite fresco?
   │  sí ──▶ lo carga y listo (no se parsea nada)
   │  no ──▼
Engine::run                        crates/lcw-engine/src/lib.rs
   │  descubrir archivos → leerlos → parsear → Capas 2 y 3 → guardar
   ▼
lcw_query::…                       pregunta sobre el grafo (puro, sin I/O)
   ▼
lcw_agent::json  /  nav::format_*  JSON o texto, recortado a un presupuesto
```

El orden dentro de `Engine::run` está en su doc comment:
*discover → read → parse (incremental o por lote) → Capas 2/3*. Después
guarda el resultado en el almacén (`persist_graph_store`).

---

**Gustavo:** ¿Por qué hay dos cachés?

**Claude:** Porque ahorran trabajo distinto.

1. **El almacén del grafo** (`graph.sqlite`, crate `lcw-graph-store`). Guarda
   el grafo completo. `lcw-agent` lo sirve si es más nuevo que el último
   archivo fuente modificado: no se parsea nada. Es lo que hace rápidos a los
   comandos repetidos.
2. **El caché de fragmentos** (`cache.rs`, dentro de `lcw-engine`). Cuando el
   almacén ya no sirve porque algo cambió, no hay que parsear *todo*. Por cada
   archivo se guarda su `FileFragment` con el hash de su contenido. Si el hash
   no cambió, se reutiliza; solo se re-extraen los archivos modificados.

Esa segunda mitad depende de una división en el trait del adaptador:

- `extract_fragment(file)`: las definiciones de un archivo y sus llamadas **sin
  resolver**. Es una función pura del texto y la ruta del archivo, así que
  cachearla es seguro. El propio trait lo exige en su doc: *"Must be a pure
  function of the file's path + text so the result is safely cacheable."*
- `resolve_fragments(…)`: junta todos los fragmentos y decide a qué definición
  apunta cada llamada. Eso necesita ver todo el repo, así que corre siempre.

**Gustavo:** O sea que lo caro es parsear, y lo que no se puede cachear por
archivo es enlazar.

**Claude:** Exacto. Se separó lo que depende de un archivo de lo que depende
del conjunto, y se cacheó la primera parte. Es el mismo truco de un compilador
con compilación separada: objetos por archivo y un paso de enlace al final.

---

**Gustavo:** `lcw-core` casi no depende de nada y todos dependen de él. ¿Por
qué?

**Claude:** Para que las dependencias fluyan en un solo sentido. Mira quién
depende de quién (leído de los `Cargo.toml`):

- `lcw-core`: de nadie.
- Los seis adaptadores: **solo** de `lcw-core`.
- `lcw-query`: de `lcw-core` y `serde`.
- `lcw-engine`: del core, la config, los adaptadores y las capas 2 y 3.

El trait `LanguageAdapter` está definido en `lcw-core`, no en el motor, y los
adaptadores lo implementan. El motor guarda un `Box<dyn LanguageAdapter>` y no
sabe qué lenguaje hay detrás. Agregar un lenguaje es agregar un crate que
implementa el trait, sin tocar el resto.

Esto tiene nombre en dos tradiciones:

- **Inversión de dependencias** (la D de SOLID): lo estable (el trait) no
  depende de lo volátil (cada parser).
- **Puertos y adaptadores** (arquitectura hexagonal): el núcleo define el
  puerto y los lados implementan adaptadores.

Y es el patrón **Strategy**: el algoritmo de parseo se intercambia detrás de
una interfaz. En Rust se resuelve con un *trait object* (`dyn`). El
`Send + Sync` del trait dice que un adaptador se puede compartir entre hilos.

**Gustavo:** ¿Y por qué `lcw-query` no depende del motor?

**Claude:** Porque una consulta solo necesita el grafo ya construido, no
saber cómo se construyó. Al depender solo de `lcw-core` y `serde`, compila
también para wasm, y por eso el CLI, el visor nativo y el webview responden
exactamente igual. La regla de [`AGENTS.md`](../../AGENTS.md) lo dice: los
front ends **dibujan, no recorren**.

---

**Gustavo:** ¿Cómo está guardado el grafo en memoria?

**Claude:** Ojo, aquí conviene no repetir de memoria la idea de "arena
propia". `CodeGraph` (`crates/lcw-core/src/graph.rs`) envuelve un
`petgraph::DiGraph<Node, Edge>`, que por dentro son vectores contiguos, y le
suma tablas de apoyo:

```rust
pub struct CodeGraph {
    graph: DiGraph<Node, Edge>,
    files: Vec<PathBuf>,
    file_index: HashMap<PathBuf, FileId>,
    qualified_index: HashMap<String, NodeId>,   // nombre → nodo, para buscar
    edge_index: HashMap<(u32, u32, u8), EdgeIndex>,
    exports: Vec<ReExport>,                     // los `pub use`, aparte
}
```

Tres decisiones se ven ahí:

- **Newtype para los ids.** `NodeId(pub u32)` en vez de un `usize` o un
  `u32` suelto. El compilador no te deja pasar un `FileId` donde va un
  `NodeId`. Es gratis en ejecución, y `Copy` hace que pasarlo sea tan barato
  como un entero.
- **`u32` y no `usize`.** Ocupa la mitad en plataformas de 64 bits, y
  `AGENTS.md` (Principio II) pide ids chicos y `Copy` para estructuras planas.
  El límite es que un grafo no puede pasar de 2³² nodos; para este tamaño de
  repos es una apuesta razonable, no una medición.
- **Los `pub use` no son nodos.** No se pueden llamar, así que viven en una
  tabla aparte (ADR 0001). Lo que no es un nodo no se mezcla en el grafo de
  llamadas.

---

**Gustavo:** ¿Y lo pesado, como rust-analyzer o la GPU?

**Claude:** Detrás de features de Cargo apagadas por defecto (`semantic`,
`gpu`). El `cargo build` normal nunca las trae, así que el camino rápido se
mantiene liviano. Es una regla explícita de `AGENTS.md`: *una dependencia
pesada o inestable no entra al camino rápido*.

---

## Qué aprendimos

| | |
|---|---|
| **Principio** | Separar lo que depende de una parte (`extract`) de lo que depende del todo (`resolve`) permite cachear la primera. |
| **Patrón** | Strategy + puertos y adaptadores: el trait vive en el núcleo, los adaptadores lo implementan, el motor elige. |
| **Principio** | Las dependencias en un solo sentido son lo que permite compilar `lcw-query` a wasm. |
| **Rust** | `Box<dyn Trait>` para intercambiar comportamiento en tiempo de ejecución; `Send + Sync` para compartirlo entre hilos. |
| **Rust** | Newtype (`NodeId(u32)`) para que el compilador distinga ids sin costo; `Copy` para pasarlos baratos. |
| **Rust** | Features de Cargo apagadas para mantener lo pesado fuera del camino rápido. |

## Dónde verlo

- Orden del motor: `Engine::run`, [`crates/lcw-engine/src/lib.rs`](../../crates/lcw-engine/src/lib.rs).
- El trait y la división extract/resolve: [`crates/lcw-core/src/adapter.rs`](../../crates/lcw-core/src/adapter.rs).
- El grafo y los ids: [`crates/lcw-core/src/graph.rs`](../../crates/lcw-core/src/graph.rs), [`ids.rs`](../../crates/lcw-core/src/ids.rs).
- Quién depende de quién: el diagrama de [`README.md`](../../README.md) y cada `Cargo.toml`.
