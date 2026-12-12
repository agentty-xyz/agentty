-- Lists the schema of the current database, one line per column, constraint,
-- index, and other object, in an order that does not depend on creation
-- order, for `schema_test.rs`. Its snapshot, `schema_catalog.txt`, was made
-- from the schema the earlier migration history produced, which the baseline
-- must equal. Columns are numbered by their position, so a different column
-- order differs; names, defaults, and expressions are those PostgreSQL stores.
SELECT line FROM (
  SELECT 1 AS part, 'extension ' || extname AS line FROM pg_extension
  UNION ALL
  SELECT 2, 'relation ' || c.relkind::text || ' ' || c.relname
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public' AND c.relname <> '_sqlx_migrations'
      AND c.relname NOT LIKE '\_sqlx\_migrations%'
  UNION ALL
  SELECT 3, 'column ' || c.relname || ' ' || row_number() OVER (PARTITION BY c.relname ORDER BY a.attnum)
      || ' ' || a.attname || ' ' || format_type(a.atttypid, a.atttypmod)
      || coalesce(' collate ' || (SELECT collname FROM pg_collation WHERE oid = a.attcollation AND a.attcollation <> t.typcollation), '')
      || CASE WHEN a.attnotnull THEN ' not null' ELSE '' END
      || coalesce(' default ' || pg_get_expr(d.adbin, d.adrelid), '')
      || CASE WHEN a.attidentity <> '' THEN ' identity ' || a.attidentity::text ELSE '' END
      || CASE WHEN a.attgenerated <> '' THEN ' generated ' || a.attgenerated::text ELSE '' END
    FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid
      JOIN pg_namespace n ON n.oid = c.relnamespace
      JOIN pg_type t ON t.oid = a.atttypid
      LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    WHERE n.nspname = 'public' AND c.relkind IN ('r', 'v') AND a.attnum > 0 AND NOT a.attisdropped
      AND c.relname <> '_sqlx_migrations'
  UNION ALL
  SELECT 4, 'constraint ' || c.relname || ' ' || k.conname || ' ' || pg_get_constraintdef(k.oid)
    FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid
      JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public' AND c.relname <> '_sqlx_migrations'
  UNION ALL
  SELECT 5, 'index ' || indexdef FROM pg_indexes
    WHERE schemaname = 'public' AND tablename <> '_sqlx_migrations'
  UNION ALL
  SELECT 6, 'trigger ' || pg_get_triggerdef(t.oid) FROM pg_trigger t
    JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE NOT t.tgisinternal AND n.nspname = 'public'
  UNION ALL
  SELECT 7, 'function ' || pg_get_functiondef(p.oid) FROM pg_proc p
    JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = 'public' AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e')
  UNION ALL
  SELECT 8, 'view ' || c.relname || ' ' || pg_get_viewdef(c.oid) FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind IN ('v', 'm')
  UNION ALL
  SELECT 9, 'type ' || t.typname || ' ' || t.typtype::text FROM pg_type t
    JOIN pg_namespace n ON n.oid = t.typnamespace
    WHERE n.nspname = 'public' AND t.typtype IN ('e', 'd', 'c') AND NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.reltype = t.oid)
  UNION ALL
  SELECT 10, 'comment ' || coalesce(objsubid::text, '') || ' ' || description FROM pg_description d
    JOIN pg_class c ON c.oid = d.objoid AND d.classoid = 'pg_class'::regclass
    JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public'
) catalog ORDER BY part, line COLLATE "C";
