# Capítulo 2 · La caminata guiada: lo que enseñó construir `Walkthrough`

Contexto: [ADR 0005](../decisions/0005-guided-walkthrough.md) decide que la
ruta de una caminata guiada es una **consulta determinista** y que un modelo
solo la narra. Este capítulo es sobre el primer paso, ya construido: el tipo
`Walkthrough` en [`crates/lcw-query/src/walk.rs`](../../crates/lcw-query/src/walk.rs),
con `lcw walk` y la herramienta `walk` del MCP.

**Gustavo:** ¿Por qué `walkthrough` no recorre el grafo por su cuenta?

**Claude:** Porque ya hay un recorrido que resuelve los problemas difíciles:
`call_tree`. Ordena a los llamados por su primer punto de llamada (el orden en
que el código los ejecuta), expande cada nodo una sola vez y marca los ciclos
como `repeat`. `walkthrough` solo pide ese árbol y lo **aplana en preorden**:
un paso por función, en la primera vez que aparece.

Esto es **composición sobre código nuevo**: en vez de escribir otro recorrido
(y otra vez los ciclos, y otra vez el orden), se reutiliza el que ya está
probado. Si `call_tree` mejora, la caminata mejora sin tocarla.

---

**Gustavo:** ¿Cómo decide qué es un paso y qué no?

**Claude:** Esta es la parte donde casi cometo un error y vale la pena
contarla. Una llamada puede terminar de tres maneras: ser un paso, plegarse en
el paso que la llama (una repetición o una hoja trivial), o ser externa. Mi
primera versión decidía eso con condiciones sueltas en dos lugares: al
recorrer y al contar cuántos pasos se cortan por `max_steps`.

Si cada lugar tiene su propia condición, tarde o temprano una cambia y la otra
no, y el conteo de `cut` ya no coincide con los pasos reales. El arreglo es
hacer esa decisión **un tipo**:

```rust
enum Fate {
    Step,      // un paso propio
    Fold,      // interna, pero no vale un paso: repetición u hoja trivial
    External,  // fuera del código analizado
}

fn fate(graph: &CodeGraph, child: &CallTreeNode, opts: &WalkOptions) -> Fate { … }
```

Tanto `visit` (el recorrido) como `count_steps` (el conteo de lo cortado)
llaman a `fate`. Un solo punto de decisión.

Esto se conoce como **parse, don't validate**: en vez de volver a preguntar
"¿es trivial?" en cada sitio, se clasifica una vez y el resto del código
trabaja con el resultado. Y en Rust se paga doble, porque un `match` sobre un
`enum` es **exhaustivo**: si mañana se agrega `Fate::Collapsed`, el compilador
marca cada `match` que no lo cubra.

---

**Gustavo:** ¿Y por qué las llamadas externas son un contador y no una lista?

**Claude:** Primero lo hice como lista, y en la salida real salía esto:

```
also calls: map, Ok, Err, to_path_buf, as_ref, ...
```

Un recorrido que debe ayudar a leer se llena de ruido. La pregunta de diseño
era **dónde** arreglarlo. Iba a filtrar en las dos vistas (texto y JSON), pero
eso habría duplicado la regla en dos renderizadores. Tu regla es no duplicar
código salvo que un comentario lo justifique, y aquí no había justificación.

La salida fue que el **dato ya llegue limpio**: `WalkStep` tiene

```rust
pub folded: Vec<NodeId>,       // internas plegadas, con nombre
pub folded_external: usize,    // externas: solo cuántas
```

Los renderizadores ya no filtran nada. El principio es **empujar las
decisiones hacia el núcleo puro y dejar los bordes solo presentando**, que es
justo lo que dice `AGENTS.md`: los front ends dibujan, no recorren.

La salida real después del cambio:

```
3. lcw_engine::Engine::run   [crates/lcw-engine/src/lib.rs:373]  @ lib.rs:360
   also calls: node_count, edge_count (+8 external)
```

---

**Gustavo:** ¿Por qué `walkthrough` devuelve `Option` y no un error?

**Claude:** Solo hay dos casos de "no hay nada que caminar": la raíz no existe
en el grafo, o es externa (no hay código). Ninguno es una falla del sistema, es
una respuesta válida: "no hay recorrido". Por eso es `Option`, y el contrato
está escrito en el doc comment (*Returns `None` when `root` is not in `graph`
or is an external node*), como pide tu regla de que toda API pública documente
sus precondiciones y errores.

El modismo de Rust que aparece es el `?` sobre un `Option`:

```rust
if graph.try_node(root)?.kind == NodeKind::External { return None; }
```

`try_node` devuelve `Option<&Node>`. El `?` corta con `None` si no existe, y si
existe sigue con el nodo. Una línea en vez de un `match` de cinco.

Los front ends traducen ese `None` a su propia forma de error: el CLI con un
mensaje, el MCP con un error de herramienta de tipo `external`.

---

**Gustavo:** ¿Cómo sabes que funciona? Un test me falló en la sesión.

**Claude:** Falló por culpa del test, y esa es una lección en sí. Cuando un
test se pone rojo hay dos posibilidades: el código está mal, o el test. Aquí
mi expectativa estaba mal: el grafo de prueba no tenía llamadas externas, así
que el resultado correcto no incluía "+1 external". Lo útil fue lo que vino
después: en vez de solo corregir el texto, **agregué una llamada externa al
grafo de prueba**, para que el test cubra el comportamiento nuevo y no solo el
caso feliz.

Los tests de `walk.rs` usan un grafo armado a mano (`fixtures::app_graph`),
que es la convención de `lcw-query`. Cada uno cubre un borde:

| Test | Qué protege |
|---|---|
| `steps_follow_the_order_the_code_runs` | el orden es el de ejecución, con padre y línea de llamada |
| `externals_fold_into_their_caller` | las externas se cuentan, no se listan |
| `a_trivial_leaf_folds_but_a_short_caller_stays_a_step` | el umbral de 3 líneas, y que una función corta que *sí* llama a otras sigue siendo un paso |
| `a_cycle_back_to_an_earlier_step_folds` | un ciclo no se repite como paso |
| `max_steps_cuts_and_counts_the_rest` | lo cortado se cuenta; `max_steps: 0` aún devuelve la raíz |
| `an_unknown_or_external_root_has_no_walk` | los dos casos de `None` |

El caso `max_steps: 0` es el tipo de borde que se olvida: en el código es
`opts.max_steps.max(1)`, porque una caminata sin raíz no tendría sentido.

---

**Gustavo:** Es el mismo resultado por CLI, por JSON y por MCP. ¿Cómo se logra?

**Claude:** Con una sola vista JSON, `lcw_agent::json::walk`, que usan tanto
`lcw walk --json` como la herramienta `walk` del MCP. El texto del CLI tiene
su propio formateador (`nav::format_walk`), pero ambos leen el mismo
`Walkthrough`. El tipo es la fuente de verdad; las vistas son proyecciones.

Cada una es una **puerta** al mismo cuarto: agregar una cuarta (el visor, en el
siguiente paso del ADR) no cambia la lógica, solo agrega otra proyección.

---

## Lo que no está resuelto (a propósito, y dicho con honestidad)

- **Recursión.** `visit` y `call_tree` son recursivos. Con el límite por
  defecto (`max_depth: 6`) no hay problema, pero `--depth` acepta valores
  grandes, y una profundidad enorme podría agotar la pila. Es un riesgo real,
  no medido; arreglarlo sería pasar a una pila explícita.
- **`max_children: usize::MAX`** se usa como "sin límite". Funciona, pero es
  un valor centinela. Un `Option<usize>` diría la intención con claridad, a
  costa de tocar la API de `call_tree`, que no era el alcance de este cambio.
- **El umbral de 3 líneas** de "hoja trivial" es una heurística. Está
  documentado y es configurable (`WalkOptions::trivial_loc`), pero no se
  midió contra repos reales.

## Qué aprendimos

| | |
|---|---|
| **Principio** | Reutilizar el recorrido que ya existe (composición) en vez de escribir otro. |
| **Principio** | No duplicar una regla en dos vistas: arreglarla en el origen, donde se produce el dato. |
| **Patrón** | Clasificar una vez en un `enum` y que todos usen la clasificación (*parse, don't validate*). |
| **Rust** | `match` exhaustivo sobre un `enum`: el compilador te avisa al agregar una variante. |
| **Rust** | `?` sobre `Option` para cortar con `None` en una línea. |
| **Rust** | `Option` para "ausencia legítima" y `Result` para "falla"; el contrato va en el doc comment. |
| **Pruebas** | Un test rojo puede ser culpa del test; al corregirlo, que cubra también el caso nuevo. |

## Dónde verlo

- El tipo, `fate` y los tests: [`crates/lcw-query/src/walk.rs`](../../crates/lcw-query/src/walk.rs).
- La vista JSON: `walk` en [`crates/lcw-agent/src/json.rs`](../../crates/lcw-agent/src/json.rs).
- El texto del CLI: `format_walk` en [`bins/lcw-cli/src/nav.rs`](../../bins/lcw-cli/src/nav.rs).
- La herramienta del MCP: `"walk"` en [`bins/lcw-mcp/src/server.rs`](../../bins/lcw-mcp/src/server.rs).
